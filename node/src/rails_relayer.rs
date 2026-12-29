//! The relayer of the rails: delivers the hub's messages to the Mailbox of a spoke chain.
//!
//! Off unless the node is started with `--rails-relayer <BRIDGE>`. Run it on one node: a
//! second relayer only pays for deliveries that the first made. Each relayer has its own
//! key, so the nonces of two relayers never collide.
//!
//! The key is the node's ECDSA key of type [`KEY_TYPE`] in its keystore. A node without
//! one generates it at start and logs its address, which pays the gas on the spoke chain.
//! To use a key of your own: `node-subtensor key insert --scheme ecdsa --key-type rrly`.
//!
//! At each finalized block the relayer asks the hub for the messages that the bridge
//! validators signed (`RailsApi::relayable`, read at the finalized block) and, one at a
//! time:
//!
//! 1. asks the Mailbox whether it delivered the message already (`delivered(id)`), and
//!    skips it if it did;
//! 2. estimates `process(metadata, message)`. The estimate runs the call: one that would
//!    fail (delivered meanwhile, signatures that the security module refuses) fails here,
//!    for no gas, and the relayer skips it;
//! 3. signs an EIP-1559 transaction with its key, sends it and waits for its receipt.
//!
//! Several relayers can serve one bridge for reliability. A relayer that finds a message
//! delivered by another (the Mailbox has it, and this relayer did not send it), or whose
//! delivery reverted, backs off: from then on it takes a message only once it has waited
//! [`BACKOFF`] undelivered. It takes every message at once again after a delivery of its
//! own. So a second relayer pays no gas while the first works, and delivers when the
//! first stops.
//!
//! The relayer counts its nonce itself, from the chain's count of its pending
//! transactions, and asks the chain again after any error. A public RPC behind a load
//! balancer can answer that count late, and two transactions with one nonce replace each
//! other.
//!
//! The gas and the fees come from the spoke chain's RPC, which may be faulty or lie. So
//! the operator sets absolute bounds ([`Bounds`]), and the relayer signs nothing over
//! them, neither a first transaction nor a replacement. A message over a bound waits, and
//! the relayer asks again at the next finalized block.
//!
//! Nothing here touches consensus: an error is logged and the relayer tries again at the
//! next finalized block.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::{FutureExt as _, StreamExt as _};
use node_subtensor_runtime::opaque::Block;
use pallet_rails::{runtime_api::RailsApi, transport::Relayable};
use sc_client_api::BlockchainEvents;
use serde_json::{Value, json};
use sp_api::ProvideRuntimeApi;
use sp_blockchain::HeaderBackend;
use sp_core::{crypto::KeyTypeId, ecdsa, hashing::keccak_256};
use sp_keystore::KeystorePtr;
use subtensor_runtime_common::AccountId;

/// The key type of the relayer's key in the node's keystore.
pub const KEY_TYPE: KeyTypeId = KeyTypeId(*b"rrly");

/// How long the relayer waits for the receipt of one delivery.
const RECEIPT_WAIT: Duration = Duration::from_secs(90);
/// How often it asks for the receipt meanwhile.
const RECEIPT_POLL: Duration = Duration::from_secs(2);
/// The gas limit of a delivery: the estimate and a fifth more.
const GAS_MARGIN_PERCENT: u128 = 120;
/// How long a relayer that another relayer was faster than waits before it takes a
/// message.
pub const BACKOFF: Duration = Duration::from_secs(60);
/// The tip when the chain gives none.
const DEFAULT_TIP: u128 = 1_000_000;
/// The most that a replacement pays, as a multiple of the fees that the chain asks now:
/// a transaction that stays unmined does not raise the fees without end.
const MAX_FEE_MULTIPLE: u128 = 4;
/// The largest answer of the RPC that the relayer reads. A block with the hashes of ten
/// thousand transactions takes less than 1 MiB.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;

/// The default bound of the gas limit. The largest message, the totals of 64 tokens signed
/// by 32 validators, takes about 5.7 million gas at its first delivery, so 6.9 million with
/// the margin. Ethereum itself takes no transaction over 16.8 million (EIP-7825).
pub const DEFAULT_MAX_GAS: u128 = 10_000_000;
/// The default bound of the priority fee: 10 gwei, several times what Ethereum and Base ask
/// when they are busy.
pub const DEFAULT_MAX_PRIORITY_FEE: u128 = 10_000_000_000;
/// The default bound of the cost of one delivery: 0.1 ETH. An ordinary delivery (a limit of
/// about 360,000 gas) stays below it up to a base fee of about 130 gwei.
pub const DEFAULT_MAX_COST: u128 = 100_000_000_000_000_000;

/// The most that the relayer signs for one transaction, whatever the RPC says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// The gas limit.
    pub gas: u128,
    /// The priority fee, in wei per gas.
    pub priority_fee: u128,
    /// The gas limit at the highest fee, in wei. The L1 data fee of an OP Stack chain such
    /// as Base is not a field of the transaction, so no bound of the relayer covers it.
    pub cost: u128,
}

impl Bounds {
    /// Refuses a transaction over a bound, and names the bound and its flag.
    fn check(&self, tx: &Eip1559) -> Result<(), String> {
        // The relayer sends no value with the call, so the gas is the whole cost.
        let cost = tx.gas.saturating_mul(tx.max_fee);
        for (what, asked, bound, flag) in [
            ("the gas limit", tx.gas, self.gas, "--rails-relayer-max-gas"),
            (
                "the priority fee in wei per gas",
                tx.tip,
                self.priority_fee,
                "--rails-relayer-max-priority-fee",
            ),
            (
                "the cost in wei",
                cost,
                self.cost,
                "--rails-relayer-max-cost",
            ),
        ] {
            if asked > bound {
                return Err(format!("{what} is {asked}, over the {bound} of {flag}"));
            }
        }
        Ok(())
    }
}

/// What the relayer serves: one bridge of the hub, and the spoke chain's RPC and Mailbox.
#[derive(Clone, Debug)]
pub struct RelayerConfig {
    pub bridge: u32,
    pub rpc: String,
    pub mailbox: [u8; 20],
    pub bounds: Bounds,
}

impl RelayerConfig {
    /// The relayer that the command line asks for, if any.
    pub fn from_cli(cli: &crate::cli::Cli) -> Result<Option<Self>, String> {
        let Some(bridge) = cli.rails_relayer else {
            return Ok(None);
        };
        let rpc = cli
            .rails_relayer_rpc
            .clone()
            .ok_or("--rails-relayer needs --rails-relayer-rpc")?;
        let mailbox = cli
            .rails_relayer_mailbox
            .as_deref()
            .ok_or("--rails-relayer needs --rails-relayer-mailbox")
            .and_then(|text| {
                parse_address(text).ok_or("--rails-relayer-mailbox: not an address")
            })?;
        Ok(Some(Self {
            bridge,
            rpc,
            mailbox,
            bounds: Bounds {
                gas: cli.rails_relayer_max_gas,
                priority_fee: cli.rails_relayer_max_priority_fee,
                cost: cli.rails_relayer_max_cost,
            },
        }))
    }
}

fn parse_address(text: &str) -> Option<[u8; 20]> {
    let bytes = hex::decode(text.trim().trim_start_matches("0x")).ok()?;
    bytes.try_into().ok()
}

/// Runs the relayer until the node stops.
pub async fn run<C>(client: Arc<C>, keystore: KeystorePtr, config: RelayerConfig)
where
    C: ProvideRuntimeApi<Block> + HeaderBackend<Block> + BlockchainEvents<Block> + Send + Sync,
    C::Api: RailsApi<Block, AccountId>,
{
    let Some(signer) = Signer::load(keystore) else {
        return;
    };
    // An RPC that does not answer at start is asked again: the relayer does not stop.
    let spoke = loop {
        match Spoke::new(&config, signer.address).await {
            Ok(spoke) => break spoke,
            Err(error) => {
                log::error!(target: "rails-relayer", "the spoke chain's RPC does not answer: {error}; trying again in a minute");
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        }
    };
    log::info!(
        target: "rails-relayer",
        "relaying bridge {} to the Mailbox 0x{} on chain {} from 0x{}",
        config.bridge,
        hex::encode(config.mailbox),
        spoke.chain_id,
        hex::encode(signer.address),
    );
    let mut state = State::default();
    let mut finality = client.finality_notification_stream();
    while finality.next().await.is_some() {
        // A round can take longer than a block: start from the newest final block.
        while let Some(Some(_)) = finality.next().now_or_never() {}
        let at = client.info().finalized_hash;
        let messages = match client.runtime_api().relayable(at, config.bridge) {
            Ok(messages) => messages,
            Err(error) => {
                log::warn!(target: "rails-relayer", "the hub's relayable messages: {error}");
                continue;
            }
        };
        state.keep_only(&messages);
        for message in messages {
            if let Err(error) = relay(&spoke, &signer, &message, &mut state).await {
                log::warn!(target: "rails-relayer", "message {}: {error}", message.nonce);
                // Ask the chain for the nonce again, and try again at the next block. A
                // stalled transaction stays noted: an error of the RPC does not mean that
                // it was mined, and its replacement still needs the higher fees.
                state.nonce = None;
                break;
            }
        }
    }
}

/// What the relayer remembers between rounds.
#[derive(Default)]
struct State {
    /// The next nonce of its key, once the chain told it.
    nonce: Option<u128>,
    /// When it first saw each message that waits, and whether it sent it.
    seen: HashMap<[u8; 32], (Instant, bool)>,
    /// Whether another relayer was faster since this one last delivered.
    backing_off: bool,
    /// A transaction that was not mined in time: its nonce and its fees. The next one
    /// replaces it at the same nonce, with fees a quarter higher, until the chain counts
    /// that nonce as used. Otherwise a transaction that the chain dropped, or that pays
    /// too little, would hold every later one of the key for good.
    stalled: Option<(u128, u128, u128)>,
}

impl State {
    /// Forgets the messages that the hub no longer offers, and notes the new ones.
    fn keep_only(&mut self, messages: &[Relayable]) {
        let now = Instant::now();
        self.seen
            .retain(|id, _| messages.iter().any(|message| message.id.0 == *id));
        for message in messages {
            self.seen.entry(message.id.0).or_insert((now, false));
        }
    }

    fn sent(&self, id: &[u8; 32]) -> bool {
        self.seen.get(id).is_some_and(|(_, sent)| *sent)
    }

    /// Whether to take the message now: always, unless backing off and it is younger
    /// than [`BACKOFF`].
    fn takes(&self, id: &[u8; 32]) -> bool {
        !self.backing_off
            || self
                .seen
                .get(id)
                .is_none_or(|(since, _)| since.elapsed() >= BACKOFF)
    }

    /// Another relayer was faster.
    fn beaten(&mut self, nonce: u64) {
        if !self.backing_off {
            log::info!(
                target: "rails-relayer",
                "message {nonce}: another relayer delivered it first; waiting {}s before taking a message",
                BACKOFF.as_secs()
            );
        }
        self.backing_off = true;
    }
}

/// Delivers one message, unless the Mailbox has it or the call would fail.
async fn relay(
    spoke: &Spoke,
    signer: &Signer,
    message: &Relayable,
    state: &mut State,
) -> Result<(), String> {
    let id = message.id.0;
    if spoke.delivered(id).await? {
        if !state.sent(&id) {
            state.beaten(message.nonce);
        }
        return Ok(());
    }
    if !state.takes(&id) {
        return Ok(());
    }
    let data = process_calldata(&message.metadata, &message.message);
    let gas = match spoke.estimate_gas(signer.address, &data).await {
        Ok(gas) => gas,
        Err(error) => {
            // The call would fail: no transaction, no gas.
            if spoke.delivered(id).await? {
                state.beaten(message.nonce);
            } else {
                log::warn!(
                    target: "rails-relayer",
                    "message {} (0x{}) would not be delivered: {error}",
                    message.nonce,
                    hex::encode(id),
                );
            }
            return Ok(());
        }
    };
    let (mut tip, mut max_fee) = spoke.fees().await?;
    // A transaction that the RPC says was dropped, kept in case it was not: some RPCs give
    // the latest nonce for `pending`, and then the transaction still waits in a pool.
    let mut seemed_dropped = None;
    if let Some((stalled, _, _)) = state.stalled {
        if spoke.nonce_at(signer.address, "latest").await? > stalled {
            // The stalled transaction, or one that replaced it, was mined.
            state.stalled = None;
            state.nonce = None;
        } else if spoke.nonce_at(signer.address, "pending").await? <= stalled {
            // Nothing waits at that nonce: the node dropped the transaction. A new one
            // goes at the chain's fees, with no replacement to outbid.
            log::info!(
                target: "rails-relayer",
                "the transaction at nonce {stalled} was dropped; sending anew at the chain's fees"
            );
            seemed_dropped = state.stalled;
            state.stalled = None;
            state.nonce = Some(stalled);
        }
    }
    let next = match (state.stalled, state.nonce) {
        (Some((stalled, old_tip, old_fee)), _) => {
            let cap = max_fee.saturating_mul(MAX_FEE_MULTIPLE);
            tip = tip.max(bumped(old_tip));
            max_fee = max_fee.max(bumped(old_fee)).max(tip);
            if max_fee > cap {
                // The fees would run far above the chain's: wait for the stalled one to
                // be mined, or for the chain's fees to rise.
                log::warn!(
                    target: "rails-relayer",
                    "message {}: the replacement at nonce {stalled} would pay {max_fee} wei per gas, over {MAX_FEE_MULTIPLE} times the chain's fees; waiting",
                    message.nonce,
                );
                return Ok(());
            }
            stalled
        }
        (None, Some(next)) => next,
        (None, None) => spoke.nonce_at(signer.address, "pending").await?,
    };
    let tx = Eip1559 {
        chain_id: spoke.chain_id,
        nonce: next,
        tip,
        max_fee,
        gas: gas.saturating_mul(GAS_MARGIN_PERCENT) / 100,
        to: spoke.mailbox,
        data,
    };
    if let Err(reason) = spoke.bounds.check(&tx) {
        // Not a failure of the message, and no sign of another relayer: the round goes on,
        // and the next one asks the RPC again.
        log::warn!(
            target: "rails-relayer",
            "message {}: not signed: {reason}; trying again at the next block",
            message.nonce,
        );
        // Nothing took the place of the transaction that seemed dropped.
        if seemed_dropped.is_some() {
            state.stalled = seemed_dropped;
        }
        return Ok(());
    }
    let raw = signer.sign(&tx)?;
    log::info!(target: "rails-relayer", "message {} (0x{}): relaying", message.nonce, hex::encode(id));
    let hash = match spoke.send_raw(&raw).await {
        Ok(hash) => hash,
        Err(error) => {
            // The node refused a new transaction at that nonce: the old one still waits
            // (an underpriced replacement). The next round outbids it.
            if seemed_dropped.is_some() {
                state.stalled = seemed_dropped;
            }
            return Err(error);
        }
    };
    state.nonce = Some(next.saturating_add(1));
    if let Some(entry) = state.seen.get_mut(&id) {
        entry.1 = true;
    }
    // Noted before the receipt is asked for: if the RPC fails meanwhile, the relayer
    // still knows the transaction waits at this nonce, and replaces it or sees it mined.
    state.stalled = Some((next, tip, max_fee));
    match spoke.receipt(&hash).await? {
        Some(true) => {
            state.backing_off = false;
            state.stalled = None;
            log::info!(target: "rails-relayer", "message {}: delivered in {hash}", message.nonce)
        }
        Some(false) => {
            // Most likely another relayer's delivery was mined first.
            state.stalled = None;
            state.beaten(message.nonce);
            log::warn!(target: "rails-relayer", "message {}: reverted in {hash}", message.nonce)
        }
        None => {
            log::warn!(
                target: "rails-relayer",
                "message {}: {hash} not mined after {}s; it will be replaced",
                message.nonce,
                RECEIPT_WAIT.as_secs()
            );
            state.stalled = Some((next, tip, max_fee));
            state.nonce = Some(next);
            if let Some(entry) = state.seen.get_mut(&id) {
                entry.1 = false;
            }
            // The round stops here: a later message would take the same nonce and push
            // this delivery out. The next round replaces it, or sees it mined.
            return Err(format!("{hash} not mined yet"));
        }
    }
    Ok(())
}

/// A fee a quarter higher, as a replacement at the same nonce needs (nodes ask for at
/// least a tenth).
fn bumped(fee: u128) -> u128 {
    fee.saturating_add(fee / 4).saturating_add(1)
}

// ---------------------------------------------------------------- the key

struct Signer {
    keystore: KeystorePtr,
    public: ecdsa::Public,
    address: [u8; 20],
}

impl Signer {
    /// The relayer's key: the first of its type in the keystore, or a new one.
    fn load(keystore: KeystorePtr) -> Option<Self> {
        let public = match keystore.ecdsa_public_keys(KEY_TYPE).first() {
            Some(public) => *public,
            None => match keystore.ecdsa_generate_new(KEY_TYPE, None) {
                Ok(public) => {
                    log::info!(target: "rails-relayer", "generated the relayer's key");
                    public
                }
                Err(error) => {
                    log::error!(target: "rails-relayer", "no key for the relayer: {error}");
                    return None;
                }
            },
        };
        let Some(address) = eth_address(&public) else {
            log::error!(target: "rails-relayer", "the relayer's key is not a secp256k1 point");
            return None;
        };
        Some(Self {
            keystore,
            public,
            address,
        })
    }

    /// The signed transaction, as `eth_sendRawTransaction` takes it.
    fn sign(&self, tx: &Eip1559) -> Result<Vec<u8>, String> {
        let hash = keccak_256(&tx.signing_payload());
        let signature = self
            .keystore
            .ecdsa_sign_prehashed(KEY_TYPE, &self.public, &hash)
            .map_err(|error| format!("signing: {error}"))?
            .ok_or("the keystore lost the relayer's key")?;
        tx.signed(&signature.0)
            .ok_or_else(|| "a signature of the wrong length".to_string())
    }
}

/// The Ethereum address of a secp256k1 key: the last 20 bytes of the hash of its point.
fn eth_address(public: &ecdsa::Public) -> Option<[u8; 20]> {
    let point = libsecp256k1::PublicKey::parse_compressed(&public.0).ok()?;
    let hash = keccak_256(point.serialize().get(1..)?);
    hash.get(12..)?.try_into().ok()
}

// ---------------------------------------------------------------- the transaction

/// An EIP-1559 transaction that calls `to` with `data` and pays nothing.
struct Eip1559 {
    chain_id: u128,
    nonce: u128,
    tip: u128,
    max_fee: u128,
    gas: u128,
    to: [u8; 20],
    data: Vec<u8>,
}

impl Eip1559 {
    fn fields(&self) -> Vec<u8> {
        let mut fields = Vec::new();
        for number in [self.chain_id, self.nonce, self.tip, self.max_fee, self.gas] {
            rlp_uint(&mut fields, number);
        }
        rlp_bytes(&mut fields, &self.to);
        rlp_uint(&mut fields, 0);
        rlp_bytes(&mut fields, &self.data);
        // No access list.
        fields.push(0xc0);
        fields
    }

    /// What the key signs: the type, then the fields.
    fn signing_payload(&self) -> Vec<u8> {
        let mut payload = vec![0x02];
        payload.extend(rlp_list(&self.fields()));
        payload
    }

    /// The transaction with a 65-byte signature: `r`, `s` and the parity of `y`.
    fn signed(&self, signature: &[u8; 65]) -> Option<Vec<u8>> {
        let mut fields = self.fields();
        rlp_uint(&mut fields, u128::from(*signature.get(64)?));
        rlp_bytes(&mut fields, strip_zeros(signature.get(..32)?));
        rlp_bytes(&mut fields, strip_zeros(signature.get(32..64)?));
        let mut raw = vec![0x02];
        raw.extend(rlp_list(&fields));
        Some(raw)
    }
}

fn strip_zeros(bytes: &[u8]) -> &[u8] {
    let first = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    bytes.get(first..).unwrap_or_default()
}

fn rlp_length(out: &mut Vec<u8>, offset: u8, length: usize) {
    if length < 56 {
        out.push(offset.saturating_add(length as u8));
    } else {
        let bytes = (length as u64).to_be_bytes();
        let length_bytes = strip_zeros(&bytes);
        out.push(
            offset
                .saturating_add(55)
                .saturating_add(length_bytes.len() as u8),
        );
        out.extend_from_slice(length_bytes);
    }
}

fn rlp_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    match bytes {
        [single] if *single < 0x80 => out.push(*single),
        _ => {
            rlp_length(out, 0x80, bytes.len());
            out.extend_from_slice(bytes);
        }
    }
}

fn rlp_uint(out: &mut Vec<u8>, number: u128) {
    rlp_bytes(out, strip_zeros(&number.to_be_bytes()));
}

fn rlp_list(items: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(items.len().saturating_add(9));
    rlp_length(&mut out, 0xc0, items.len());
    out.extend_from_slice(items);
    out
}

// ---------------------------------------------------------------- the calls

fn selector(signature: &str) -> [u8; 4] {
    let hash = keccak_256(signature.as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

/// `delivered(bytes32 id)`.
fn delivered_calldata(id: [u8; 32]) -> Vec<u8> {
    let mut data = selector("delivered(bytes32)").to_vec();
    data.extend(id);
    data
}

/// `process(bytes metadata, bytes message)`.
fn process_calldata(metadata: &[u8], message: &[u8]) -> Vec<u8> {
    fn word(number: usize) -> [u8; 32] {
        let mut word = [0u8; 32];
        word[24..].copy_from_slice(&(number as u64).to_be_bytes());
        word
    }
    fn padded(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend(word(bytes.len()));
        out.extend_from_slice(bytes);
        let rest = bytes.len() % 32;
        if rest != 0 {
            out.extend(std::iter::repeat_n(0u8, 32usize.saturating_sub(rest)));
        }
    }
    let mut tail = Vec::new();
    padded(&mut tail, metadata);
    let second = 64usize.saturating_add(tail.len());
    padded(&mut tail, message);
    let mut data = selector("process(bytes,bytes)").to_vec();
    data.extend(word(64));
    data.extend(word(second));
    data.extend(tail);
    data
}

// ---------------------------------------------------------------- the spoke chain's RPC

struct Spoke {
    http: reqwest::Client,
    url: String,
    chain_id: u128,
    mailbox: [u8; 20],
    bounds: Bounds,
}

impl Spoke {
    async fn new(config: &RelayerConfig, _from: [u8; 20]) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| error.to_string())?;
        let mut spoke = Self {
            http,
            url: config.rpc.clone(),
            chain_id: 0,
            mailbox: config.mailbox,
            bounds: config.bounds,
        };
        spoke.chain_id = quantity(&spoke.call("eth_chainId", json!([])).await?)?;
        Ok(spoke)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut response = self
            .http
            .post(&self.url)
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("{method}: {error}"))?;
        let mut answer = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("{method}: {error}"))?
        {
            if answer.len().saturating_add(chunk.len()) > MAX_ANSWER_BYTES {
                return Err(format!(
                    "{method}: an answer larger than {MAX_ANSWER_BYTES} bytes"
                ));
            }
            answer.extend_from_slice(&chunk);
        }
        let response: Value =
            serde_json::from_slice(&answer).map_err(|error| format!("{method}: {error}"))?;
        if let Some(error) = response.get("error") {
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("an error without a message");
            return Err(format!("{method}: {text}"));
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| format!("{method}: no result"))
    }

    async fn delivered(&self, id: [u8; 32]) -> Result<bool, String> {
        let call = json!({"to": hex0x(&self.mailbox), "data": hex0x(&delivered_calldata(id))});
        let answer = self.call("eth_call", json!([call, "latest"])).await?;
        Ok(quantity(&answer)? != 0)
    }

    async fn estimate_gas(&self, from: [u8; 20], data: &[u8]) -> Result<u128, String> {
        let call = json!({"from": hex0x(&from), "to": hex0x(&self.mailbox), "data": hex0x(data)});
        quantity(&self.call("eth_estimateGas", json!([call])).await?)
    }

    async fn nonce_at(&self, from: [u8; 20], block: &str) -> Result<u128, String> {
        quantity(
            &self
                .call("eth_getTransactionCount", json!([hex0x(&from), block]))
                .await?,
        )
    }

    /// The tip, and the most a unit of gas may cost: twice the base fee and the tip.
    async fn fees(&self) -> Result<(u128, u128), String> {
        let tip = match self.call("eth_maxPriorityFeePerGas", json!([])).await {
            Ok(answer) => quantity(&answer)?,
            Err(_) => DEFAULT_TIP,
        };
        let block = self
            .call("eth_getBlockByNumber", json!(["latest", false]))
            .await?;
        let base = block
            .get("baseFeePerGas")
            .map(quantity)
            .transpose()?
            .unwrap_or(0);
        Ok((tip, base.saturating_mul(2).saturating_add(tip)))
    }

    async fn send_raw(&self, raw: &[u8]) -> Result<String, String> {
        let answer = self
            .call("eth_sendRawTransaction", json!([hex0x(raw)]))
            .await?;
        answer
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "eth_sendRawTransaction: no hash".to_string())
    }

    /// Whether the transaction succeeded, once mined; `None` if it was not mined in time.
    async fn receipt(&self, hash: &str) -> Result<Option<bool>, String> {
        let deadline = tokio::time::Instant::now()
            .checked_add(RECEIPT_WAIT)
            .ok_or("a deadline beyond the clock")?;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(RECEIPT_POLL).await;
            // An error of the RPC while the transaction waits is asked again: it says
            // nothing of the transaction.
            let receipt = match self.call("eth_getTransactionReceipt", json!([hash])).await {
                Ok(receipt) => receipt,
                Err(error) => {
                    log::debug!(target: "rails-relayer", "the receipt of {hash}: {error}");
                    continue;
                }
            };
            if let Some(status) = receipt.get("status") {
                return Ok(Some(quantity(status)? == 1));
            }
        }
        Ok(None)
    }
}

fn hex0x(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

/// A number in the RPC's hex, or a 32-byte word of `eth_call`.
fn quantity(value: &Value) -> Result<u128, String> {
    let text = value.as_str().ok_or("a number that is not a string")?;
    let digits = text.trim_start_matches("0x");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Ok(0);
    }
    u128::from_str_radix(digits, 16).map_err(|error| format!("{text}: {error}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use sp_core::Pair as _;

    #[test]
    fn the_address_of_a_key_is_ethereums() {
        // The key 1, whose address every Ethereum tool gives.
        let mut secret = [0u8; 32];
        secret[31] = 1;
        let pair = ecdsa::Pair::from_seed(&secret);
        assert_eq!(
            hex::encode(eth_address(&pair.public()).unwrap()),
            "7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn the_calls_are_encoded_as_solidity_encodes_them() {
        // `cast calldata "process(bytes,bytes)" 0x0102 0x030405`
        assert_eq!(
            hex::encode(process_calldata(&[1, 2], &[3, 4, 5])),
            concat!(
                "7c39d130",
                "0000000000000000000000000000000000000000000000000000000000000040",
                "0000000000000000000000000000000000000000000000000000000000000080",
                "0000000000000000000000000000000000000000000000000000000000000002",
                "0102000000000000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000000000000000003",
                "0304050000000000000000000000000000000000000000000000000000000000",
            )
        );
        assert_eq!(hex::encode(selector("delivered(bytes32)")), "e495f1d4");
    }

    #[test]
    fn a_signed_transaction_is_what_ethereum_tools_make() {
        // `cast mktx --private-key 0x…01 --chain 84532 --nonce 7 --gas-limit 100000
        //  --priority-gas-price 1000000 --gas-price 3000000 <to> 0x0102`
        let mut secret = [0u8; 32];
        secret[31] = 1;
        let pair = ecdsa::Pair::from_seed(&secret);
        let tx = Eip1559 {
            chain_id: 84532,
            nonce: 7,
            tip: 1_000_000,
            max_fee: 3_000_000,
            gas: 100_000,
            to: [0x66; 20],
            data: vec![1, 2],
        };
        let signature = pair.sign_prehashed(&keccak_256(&tx.signing_payload()));
        let raw = tx.signed(&signature.0).unwrap();
        assert_eq!(hex::encode(raw), EXPECTED_RAW);
    }

    const EXPECTED_RAW: &str = "02f86e83014a3407830f4240832dc6c0830186a094666666666666666666666666666666666666666680820102c001a0f0b9de940a0f0e258f840227eac8a1c09956925821d9d13cbbf5f024943c9853a0205e6f4fb4d284dd75dee01f025c4f9bcb8314695a678f572e10c9a738b8cabf";

    /// What the fake RPC of the spoke chain answers, and what it was sent.
    struct Chain {
        estimate: u128,
        tip: u128,
        base_fee: u128,
        latest: u128,
        pending: u128,
        /// Whether it refuses a transaction, as a node refuses an underpriced replacement.
        refuses: bool,
        sent: Vec<String>,
    }

    impl Default for Chain {
        /// An ordinary delivery on a calm Ethereum.
        fn default() -> Self {
            Self {
                estimate: 280_000,
                tip: GWEI,
                base_fee: 5 * GWEI,
                latest: 7,
                pending: 7,
                refuses: false,
                sent: vec![],
            }
        }
    }

    const GWEI: u128 = 1_000_000_000;
    const DEFAULTS: Bounds = Bounds {
        gas: DEFAULT_MAX_GAS,
        priority_fee: DEFAULT_MAX_PRIORITY_FEE,
        cost: DEFAULT_MAX_COST,
    };

    /// A relayer in front of a fake RPC over HTTP.
    struct Bench {
        chain: Arc<std::sync::Mutex<Chain>>,
        spoke: Spoke,
        signer: Signer,
        state: State,
        _server: jsonrpsee::server::ServerHandle,
    }

    impl Bench {
        async fn new(chain: Chain, bounds: Bounds) -> Self {
            type Shared = Arc<std::sync::Mutex<Chain>>;
            fn hex(number: u128) -> Value {
                json!(format!("0x{number:x}"))
            }
            let chain: Shared = Arc::new(std::sync::Mutex::new(chain));
            let mut module = jsonrpsee::RpcModule::new(chain.clone());
            module
                .register_method("eth_chainId", |_, _, _| hex(1))
                .unwrap();
            // The Mailbox delivered nothing.
            module
                .register_method("eth_call", |_, _, _| hex(0))
                .unwrap();
            module
                .register_method("eth_estimateGas", |_, chain, _| {
                    hex(chain.lock().unwrap().estimate)
                })
                .unwrap();
            module
                .register_method("eth_maxPriorityFeePerGas", |_, chain, _| {
                    hex(chain.lock().unwrap().tip)
                })
                .unwrap();
            module
                .register_method(
                    "eth_getBlockByNumber",
                    |_, chain, _| json!({"baseFeePerGas": hex(chain.lock().unwrap().base_fee)}),
                )
                .unwrap();
            module
                .register_method("eth_getTransactionCount", |params, chain, _| {
                    let (_, block): (String, String) = params.parse().unwrap();
                    let chain = chain.lock().unwrap();
                    hex(if block == "latest" {
                        chain.latest
                    } else {
                        chain.pending
                    })
                })
                .unwrap();
            module
                .register_method("eth_sendRawTransaction", |params, chain, _| {
                    let mut chain = chain.lock().unwrap();
                    let raw: String = params.one().unwrap();
                    chain.sent.push(raw);
                    if chain.refuses {
                        return Err(jsonrpsee::types::ErrorObjectOwned::owned(
                            -32000,
                            "replacement transaction underpriced",
                            None::<()>,
                        ));
                    }
                    Ok(json!("0xaa"))
                })
                .unwrap();
            module
                .register_method(
                    "eth_getTransactionReceipt",
                    |_, _, _| json!({"status": "0x1"}),
                )
                .unwrap();
            module
                .register_method("huge", |_, _, _| "a".repeat(MAX_ANSWER_BYTES))
                .unwrap();
            let server = jsonrpsee::server::Server::builder()
                .build("127.0.0.1:0")
                .await
                .unwrap();
            let config = RelayerConfig {
                bridge: 1,
                rpc: format!("http://{}", server.local_addr().unwrap()),
                mailbox: [0x66; 20],
                bounds,
            };
            let server = server.start(module);
            let signer =
                Signer::load(Arc::new(sp_keystore::testing::MemoryKeystore::new())).unwrap();
            Self {
                chain,
                spoke: Spoke::new(&config, signer.address).await.unwrap(),
                signer,
                state: State::default(),
                _server: server,
            }
        }

        async fn relay(&mut self, message: &Relayable) -> Result<(), String> {
            self.state.keep_only(std::slice::from_ref(message));
            relay(&self.spoke, &self.signer, message, &mut self.state).await
        }

        fn sent(&self) -> Vec<String> {
            self.chain.lock().unwrap().sent.clone()
        }

        /// The transaction that delivers `relayable(1)`, as the RPC should get it.
        fn delivery(&self, nonce: u128, tip: u128, max_fee: u128, gas: u128) -> String {
            let tx = Eip1559 {
                chain_id: 1,
                nonce,
                tip,
                max_fee,
                gas,
                to: [0x66; 20],
                data: process_calldata(&[], &[]),
            };
            hex0x(&self.signer.sign(&tx).unwrap())
        }
    }

    fn on_a_runtime(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    }

    /// The relayer signs nothing for `chain`, keeps its state, and delivers the message
    /// once the RPC quotes ordinary fees again.
    fn waits_out(chain: Chain) {
        on_a_runtime(async {
            let mut bench = Bench::new(chain, DEFAULTS).await;
            let message = relayable(1);
            assert_eq!(bench.relay(&message).await, Ok(()));
            assert_eq!(bench.sent(), Vec::<String>::new());
            assert!(!bench.state.backing_off, "no other relayer was faster");
            assert!(!bench.state.sent(&message.id.0));
            assert_eq!(bench.state.stalled, None);

            *bench.chain.lock().unwrap() = Chain::default();
            assert_eq!(bench.relay(&message).await, Ok(()));
            assert_eq!(bench.sent(), [bench.delivery(7, GWEI, 11 * GWEI, 336_000)]);
        });
    }

    #[test]
    fn a_priority_fee_over_the_bound_is_not_signed() {
        waits_out(Chain {
            tip: DEFAULT_MAX_PRIORITY_FEE + 1,
            ..Chain::default()
        });
    }

    #[test]
    fn a_gas_estimate_over_the_bound_is_not_signed() {
        // Within the bound before the margin, over it with the margin. The fees are low,
        // so that the cost is not over its bound.
        waits_out(Chain {
            estimate: 9_000_000,
            tip: 1,
            base_fee: 1,
            ..Chain::default()
        });
    }

    #[test]
    fn a_cost_over_the_bound_is_not_signed() {
        // The base fee alone is absurd: the gas and the priority fee are ordinary.
        waits_out(Chain {
            base_fee: 200 * GWEI,
            ..Chain::default()
        });
        // Numbers that overflow are over the bound, too.
        waits_out(Chain {
            base_fee: u128::MAX,
            ..Chain::default()
        });
    }

    #[test]
    fn ordinary_and_busy_fees_pass_the_default_bounds() {
        let tx = |gas: u128, tip: u128, base_fee: u128| Eip1559 {
            chain_id: 1,
            nonce: 0,
            tip,
            max_fee: base_fee * 2 + tip,
            gas: gas * GAS_MARGIN_PERCENT / 100,
            to: [0; 20],
            data: vec![],
        };
        // An ordinary delivery: Base, a calm Ethereum and a busy one.
        assert_eq!(DEFAULTS.check(&tx(300_000, 1_000_000, 5_000_000)), Ok(()));
        assert_eq!(DEFAULTS.check(&tx(300_000, GWEI, 5 * GWEI)), Ok(()));
        assert_eq!(DEFAULTS.check(&tx(300_000, 5 * GWEI, 130 * GWEI)), Ok(()));
        // A delivery that creates a token.
        assert_eq!(DEFAULTS.check(&tx(1_600_000, 2 * GWEI, 20 * GWEI)), Ok(()));
        // The largest message.
        assert_eq!(DEFAULTS.check(&tx(5_800_000, GWEI, 5 * GWEI)), Ok(()));
    }

    #[test]
    fn a_refusal_names_the_bound_and_its_flag() {
        let bounds = Bounds {
            gas: 100,
            priority_fee: 10,
            cost: 1_000,
        };
        let tx = |gas, tip, max_fee| Eip1559 {
            chain_id: 1,
            nonce: 0,
            tip,
            max_fee,
            gas,
            to: [0; 20],
            data: vec![],
        };
        assert_eq!(bounds.check(&tx(100, 10, 10)), Ok(()));
        assert_eq!(
            bounds.check(&tx(101, 1, 1)).unwrap_err(),
            "the gas limit is 101, over the 100 of --rails-relayer-max-gas"
        );
        assert_eq!(
            bounds.check(&tx(1, 11, 11)).unwrap_err(),
            "the priority fee in wei per gas is 11, over the 10 of --rails-relayer-max-priority-fee"
        );
        assert_eq!(
            bounds.check(&tx(100, 10, 11)).unwrap_err(),
            "the cost in wei is 1100, over the 1000 of --rails-relayer-max-cost"
        );
        // The cost does not wrap around.
        assert!(bounds.check(&tx(2, 1, u128::MAX)).is_err());
    }

    #[test]
    fn a_replacement_over_a_bound_is_not_signed_and_the_stalled_one_stays_noted() {
        on_a_runtime(async {
            // The one that waits at nonce 7 pays 9 gwei of tip: a quarter more is too much.
            let stalled = Some((7, 9 * GWEI, 19 * GWEI));
            let mut bench = Bench::new(
                Chain {
                    pending: 8,
                    ..Chain::default()
                },
                DEFAULTS,
            )
            .await;
            bench.state.stalled = stalled;
            let message = relayable(1);
            assert_eq!(bench.relay(&message).await, Ok(()));
            assert_eq!(bench.sent(), Vec::<String>::new());
            assert_eq!(bench.state.stalled, stalled);
            assert!(!bench.state.backing_off);

            // Once it is mined, the message goes at the next nonce, at the chain's fees.
            bench.chain.lock().unwrap().latest = 8;
            assert_eq!(bench.relay(&message).await, Ok(()));
            assert_eq!(bench.sent(), [bench.delivery(8, GWEI, 11 * GWEI, 336_000)]);
        });
    }

    #[test]
    fn a_replacement_within_the_bounds_is_sent() {
        on_a_runtime(async {
            let mut bench = Bench::new(
                Chain {
                    pending: 8,
                    ..Chain::default()
                },
                DEFAULTS,
            )
            .await;
            bench.state.stalled = Some((7, 2 * GWEI, 12 * GWEI));
            assert_eq!(bench.relay(&relayable(1)).await, Ok(()));
            let expected = bench.delivery(7, 2 * GWEI * 5 / 4 + 1, 12 * GWEI * 5 / 4 + 1, 336_000);
            assert_eq!(bench.sent(), [expected]);
        });
    }

    #[test]
    fn a_refusal_does_not_forget_a_transaction_that_only_seemed_dropped() {
        on_a_runtime(async {
            // This RPC gives the latest nonce for `pending`, so the transaction at nonce 7
            // seems dropped, but it still waits.
            let stalled = Some((7, 2 * GWEI, 12 * GWEI));
            let mut bench = Bench::new(
                Chain {
                    tip: DEFAULT_MAX_PRIORITY_FEE + 1,
                    ..Chain::default()
                },
                DEFAULTS,
            )
            .await;
            bench.state.stalled = stalled;
            let message = relayable(1);
            assert_eq!(bench.relay(&message).await, Ok(()));
            assert_eq!(bench.sent(), Vec::<String>::new());
            assert_eq!(bench.state.stalled, stalled);

            // The node refuses the new transaction at that nonce: the next round outbids.
            *bench.chain.lock().unwrap() = Chain {
                refuses: true,
                ..Chain::default()
            };
            assert!(bench.relay(&message).await.is_err());
            assert_eq!(bench.state.stalled, stalled);
        });
    }

    #[test]
    fn a_message_over_a_bound_does_not_hold_the_others() {
        on_a_runtime(async {
            let mut bench = Bench::new(
                Chain {
                    estimate: 20_000_000,
                    ..Chain::default()
                },
                DEFAULTS,
            )
            .await;
            assert_eq!(bench.relay(&relayable(1)).await, Ok(()));
            // `run` goes on to the next message after `Ok`; that one takes less gas.
            bench.chain.lock().unwrap().estimate = 280_000;
            assert_eq!(bench.relay(&relayable(2)).await, Ok(()));
            assert_eq!(bench.sent(), [bench.delivery(7, GWEI, 11 * GWEI, 336_000)]);
        });
    }

    #[test]
    fn the_flags_set_the_bounds() {
        use clap::Parser as _;
        let base = [
            "node-subtensor",
            "--rails-relayer=1",
            "--rails-relayer-rpc=http://127.0.0.1:1",
            "--rails-relayer-mailbox=0x6666666666666666666666666666666666666666",
        ];
        let bounds = |flags: &[&str]| {
            let cli = crate::cli::Cli::try_parse_from(base.iter().chain(flags)).unwrap();
            RelayerConfig::from_cli(&cli).unwrap().unwrap().bounds
        };
        assert_eq!(bounds(&[]), DEFAULTS);
        let custom = Bounds {
            gas: 336_000,
            priority_fee: GWEI,
            cost: 336_000 * 11 * GWEI,
        };
        assert_eq!(
            bounds(&[
                "--rails-relayer-max-gas=336000",
                "--rails-relayer-max-priority-fee=1000000000",
                "--rails-relayer-max-cost=3696000000000000",
            ]),
            custom
        );
        // A node without a relayer starts without any of the flags.
        let cli = crate::cli::Cli::try_parse_from(["node-subtensor"]).unwrap();
        assert!(RelayerConfig::from_cli(&cli).unwrap().is_none());

        on_a_runtime(async {
            // Exactly the ordinary delivery passes; each bound one lower refuses it.
            for (bounds, sends) in [
                (custom, 1),
                (
                    Bounds {
                        gas: custom.gas - 1,
                        ..custom
                    },
                    0,
                ),
                (
                    Bounds {
                        priority_fee: custom.priority_fee - 1,
                        ..custom
                    },
                    0,
                ),
                (
                    Bounds {
                        cost: custom.cost - 1,
                        ..custom
                    },
                    0,
                ),
            ] {
                let mut bench = Bench::new(Chain::default(), bounds).await;
                assert_eq!(bench.relay(&relayable(1)).await, Ok(()));
                assert_eq!(bench.sent().len(), sends, "{bounds:?}");
            }
        });
    }

    #[test]
    fn an_answer_that_is_too_large_is_an_error() {
        on_a_runtime(async {
            let bench = Bench::new(Chain::default(), DEFAULTS).await;
            let error = bench.spoke.call("huge", json!([])).await.unwrap_err();
            assert!(error.contains("larger than"), "{error}");
        });
    }

    fn relayable(byte: u8) -> Relayable {
        Relayable {
            nonce: u64::from(byte),
            id: sp_core::H256::repeat_byte(byte),
            message: vec![],
            metadata: vec![],
        }
    }

    #[test]
    fn a_relayer_that_another_was_faster_than_waits_a_minute_for_a_message() {
        let mut state = State::default();
        let (first, second) = (relayable(1), relayable(2));
        state.keep_only(&[first.clone(), second.clone()]);
        assert!(
            state.takes(&first.id.0),
            "a relayer takes every message at first"
        );

        state.beaten(first.nonce);
        assert!(!state.takes(&second.id.0), "a new message waits");
        // A message that waited a minute is taken.
        state.seen.insert(
            second.id.0,
            (Instant::now().checked_sub(BACKOFF).unwrap(), false),
        );
        assert!(state.takes(&second.id.0));

        // The messages that the hub no longer offers are forgotten.
        state.keep_only(std::slice::from_ref(&second));
        assert_eq!(state.seen.len(), 1);
    }

    #[test]
    fn a_replacement_pays_enough_more_to_replace() {
        // Nodes take a replacement at the same nonce for a tenth more; it pays a quarter.
        for fee in [0u128, 1, 7, 1_000_000_000, u128::MAX / 2] {
            let more = bumped(fee);
            assert!(more > fee);
            assert!(more >= fee + fee / 10);
        }
        assert_eq!(bumped(u128::MAX), u128::MAX);
    }

    #[test]
    fn quantities_and_words_read_as_numbers() {
        assert_eq!(quantity(&json!("0x0")).unwrap(), 0);
        assert_eq!(quantity(&json!("0x14a34")).unwrap(), 84532);
        let word = format!("0x{}1", "0".repeat(63));
        assert_eq!(quantity(&json!(word)).unwrap(), 1);
        assert_eq!(
            quantity(&json!(format!("0x{}", "0".repeat(64)))).unwrap(),
            0
        );
    }
}
