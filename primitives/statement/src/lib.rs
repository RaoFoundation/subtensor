//! Shared wire types, constants, and traits for Subtensor's chain-gated statement store.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use blake2::{Blake2b, Digest, digest::consts::U32};
use codec::{Decode, DecodeAll, Encode};

/// 32-byte account identifier (`AccountId32`).
pub type AccountId = [u8; 32];
/// 32-byte statement hash (`BLAKE2b-256` of canonical encoded bytes).
pub type Hash = [u8; 32];
/// 32-byte public space identifier.
pub type SpaceId = [u8; 32];
/// 32-byte opaque private topic identifier.
pub type Topic = [u8; 32];
/// 32-byte replaceable record channel identifier (one live statement per slot).
pub type Channel = [u8; 32];

/// Rolling retention window on full nodes (30 days in seconds).
pub const RETENTION_SECS: u64 = 30 * 24 * 3600;
/// Rolling retention window in milliseconds.
pub const RETENTION_MS: u64 = RETENTION_SECS * 1000;
/// Recommended client republish interval for long-lived slotted statements (15 days in seconds).
pub const REPUBLISH_INTERVAL_SECS: u64 = RETENTION_SECS / 2;
/// Maximum allowed clock skew for timestamps (60 seconds).
pub const CLOCK_SKEW_SECS: u64 = 60;
/// Maximum allowed clock skew in milliseconds.
pub const CLOCK_SKEW_MS: u64 = CLOCK_SKEW_SECS * 1000;
/// Maximum canonical encoded size of an unslotted message statement (16 KiB).
pub const MAX_MESSAGE_SIZE: usize = 16 * 1024;
/// Maximum canonical encoded size of a slotted record statement (64 KiB).
pub const MAX_RECORD_SIZE: usize = 64 * 1024;
/// Fixed index and metadata overhead charged per stored statement (256 bytes).
pub const STATEMENT_OVERHEAD: usize = 256;
/// Dedicated per-space byte quota for `Scope::Moderation` statements (1 MiB).
pub const SPACE_MOD_BUDGET: u64 = 1024 * 1024;
/// Maximum channels in a space.
pub const MAX_CHANNELS: usize = 32;
/// Maximum listed moderators in a space.
pub const MAX_MODERATORS: usize = 16;

/// Domain-separated `BLAKE2b-256` over the raw concatenation of `parts`.
pub fn blake2_256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Blake2b::<U32>::new();
    for part in parts {
        Digest::update(&mut hasher, part);
    }
    hasher.finalize().into()
}

/// 32-byte array that serializes as `"0x<64 lowercase hex>"` over JSON-RPC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Encode, Decode)]
pub struct HexBytes32(pub [u8; 32]);

impl From<[u8; 32]> for HexBytes32 {
    fn from(v: [u8; 32]) -> Self {
        Self(v)
    }
}

impl From<HexBytes32> for [u8; 32] {
    fn from(v: HexBytes32) -> Self {
        v.0
    }
}

impl AsRef<[u8; 32]> for HexBytes32 {
    fn as_ref(&self) -> &[u8; 32] {
        &self.0
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for HexBytes32 {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = alloc::string::String::with_capacity(66);
        out.push_str("0x");
        out.push_str(&hex::encode(self.0));
        serializer.serialize_str(&out)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for HexBytes32 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s: alloc::string::String = serde::Deserialize::deserialize(deserializer)?;
        let stripped = s.strip_prefix("0x").unwrap_or(&s);
        let bytes = hex::decode(stripped).map_err(serde::de::Error::custom)?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 32-byte hex string"))?;
        Ok(Self(arr))
    }
}

/// Disjoint routing scope for a statement. Public, moderation, and private namespaces can never
/// collide on the wire or in storage indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", rename_all = "camelCase"))]
pub enum Scope {
    /// Public channel message (`channel` slot must be `None`).
    #[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
    Public {
        #[cfg_attr(feature = "serde", serde(with = "hex_bytes32_serde"))]
        space: SpaceId,
        channel_id: u16,
    },
    /// Public space moderation action from an active moderator (`channel` slot must be `Some`).
    Moderation {
        #[cfg_attr(feature = "serde", serde(with = "hex_bytes32_serde"))]
        space: SpaceId,
    },
    /// Opaque private topic (`channel: None` for messages, `Some(ch)` for replaceable records).
    Private {
        #[cfg_attr(feature = "serde", serde(with = "hex_bytes32_serde"))]
        topic: Topic,
    },
}

#[cfg(feature = "serde")]
mod hex_bytes32_serde {
    use super::HexBytes32;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        HexBytes32(*v).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        HexBytes32::deserialize(d).map(|h| h.0)
    }
}

impl Scope {
    /// Fixed 35-byte database key representation (prefix tag + payload).
    pub fn db_key(&self) -> [u8; 35] {
        let mut out = [0u8; 35];
        match *self {
            Self::Public { space, channel_id } => {
                out[0] = 0;
                out[1..33].copy_from_slice(&space);
                out[33..35].copy_from_slice(&channel_id.to_be_bytes());
            }
            Self::Moderation { space } => {
                out[0] = 1;
                out[1..33].copy_from_slice(&space);
            }
            Self::Private { topic } => {
                out[0] = 2;
                out[1..33].copy_from_slice(&topic);
            }
        }
        out
    }
}

/// Signed body of a statement.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct StatementBody {
    pub author: AccountId,
    pub scope: Scope,
    /// `None` for append-only messages; `Some(ch)` for replaceable records (highest `(time, hash)` wins).
    pub channel: Option<Channel>,
    /// Author-asserted Unix timestamp in milliseconds.
    pub time: u64,
    pub data: Vec<u8>,
}

/// Cryptographic signature over [`Statement::signing_message`] by [`Statement::signer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum StatementSignature {
    Sr25519([u8; 64]),
    Ed25519([u8; 64]),
}

/// Canonical wire statement shared by node store, gossip, sync, RPC, and SDK.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Statement {
    pub body: StatementBody,
    pub signer: [u8; 32],
    pub signature: StatementSignature,
}

impl Statement {
    /// Domain-separated bytes signed by `signer` with sr25519 (`b"substrate"` context) or ed25519.
    pub fn signing_message(genesis: &[u8; 32], body: &StatementBody) -> Vec<u8> {
        let encoded_body = body.encode();
        let mut msg =
            Vec::with_capacity(9usize.saturating_add(32).saturating_add(encoded_body.len()));
        msg.extend_from_slice(b"samp/stmt");
        msg.extend_from_slice(genesis);
        msg.extend_from_slice(&encoded_body);
        msg
    }

    /// Hash of already-encoded canonical statement bytes.
    pub fn hash_encoded(raw: &[u8]) -> Hash {
        blake2_256(&[raw])
    }

    /// Hash of this statement's canonical SCALE encoding.
    pub fn hash(&self) -> Hash {
        Self::hash_encoded(&self.encode())
    }

    /// Maximum allowed encoded size for this statement.
    pub fn max_size(&self) -> usize {
        if self.body.channel.is_some() {
            MAX_RECORD_SIZE
        } else {
            MAX_MESSAGE_SIZE
        }
    }

    /// Effective storage cost including fixed index overhead.
    pub fn effective_size(raw_len: usize) -> usize {
        raw_len.saturating_add(STATEMENT_OVERHEAD)
    }

    /// Decodes `raw` strictly: canonical SCALE encoding, within size limit, and valid scope/channel pairing.
    pub fn decode_canonical(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() > MAX_RECORD_SIZE {
            return Err("statement exceeds max record size");
        }
        let stmt = Self::decode_all(&mut &*raw).map_err(|_| "malformed statement encoding")?;
        if stmt.encode() != raw {
            return Err("non-canonical statement encoding");
        }
        if raw.len() > stmt.max_size() {
            return Err("statement exceeds max message size");
        }
        match (stmt.body.scope, stmt.body.channel) {
            (Scope::Public { .. }, Some(_)) => {
                return Err("public channel message must not set channel slot");
            }
            (Scope::Moderation { .. }, None) => {
                return Err("moderation statement must set channel slot");
            }
            _ => {}
        }
        Ok(stmt)
    }
}

/// Canonical payload of `Scope::Moderation { space }` (signed by an active moderator of `space`).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum ModAction {
    /// Remove a public message in `space`. Channel slot must equal `H("samp/rm", target)`.
    Remove { target: Hash },
    /// Ban or unban a non-moderator in `space`. Channel slot must equal `H("samp/ban", account)`.
    Ban { account: AccountId, active: bool },
}

impl ModAction {
    /// Exact required `StatementBody::channel` slot for this moderation action.
    pub fn expected_channel(&self) -> Channel {
        match *self {
            Self::Remove { target } => blake2_256(&[b"samp/rm", &target]),
            Self::Ban { account, .. } => blake2_256(&[b"samp/ban", &account]),
        }
    }

    /// Encodes as canonical `SCALE(ModAction)`.
    pub fn encode_payload(&self) -> Vec<u8> {
        self.encode()
    }

    /// Decodes canonical `SCALE(ModAction)`.
    pub fn decode_canonical(data: &[u8]) -> Option<Self> {
        let action = Self::decode_all(&mut &*data).ok()?;
        if action.encode() != data {
            return None;
        }
        Some(action)
    }
}

/// Origin of a submitted statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementSource {
    /// Submitted via local JSON-RPC (`statement_submit`).
    Local,
    /// Received from a live P2P gossip peer (`/<genesis>/statement/1`).
    Network,
    /// Fetched during Negentropy set reconciliation (`/<genesis>/statements-sync/1`).
    Sync,
}

/// Reason a syntactically valid statement was refused under this node's current view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub enum RefusalReason {
    OutOfWindow,
    Unauthorized,
    Removed,
    Banned,
    Superseded,
    BudgetExceeded,
    RateLimited,
}

/// Outcome of admitting a statement to the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "status", content = "reason", rename_all = "camelCase")
)]
pub enum SubmitResult {
    New,
    Known,
    /// Permanent peer fault: malformed encoding, oversized, invalid scope/channel, or bad signature.
    Malformed,
    /// Node-local or finalized-state refusal; peers are not penalized (except `Unauthorized`).
    Refused(RefusalReason),
    /// Local storage error while reading or committing the statement.
    InternalError,
}

/// Unified filter for `statement_read` and `statement_subscribe`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "camelCase"))]
pub enum Filter {
    /// Direct fetch by statement hashes (1..=128).
    Ids { ids: Vec<HexBytes32> },
    /// Newest-first cursor-paginated query across scopes (1..=512).
    Scopes {
        scopes: Vec<Scope>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        authors: Option<Vec<HexBytes32>>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        since: Option<u64>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        before: Option<(u64, HexBytes32)>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        limit: Option<u32>,
    },
    /// Newest-first cursor-paginated public messages across all spaces by authors (1..=128).
    Authors {
        authors: Vec<HexBytes32>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        since: Option<u64>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        before: Option<(u64, HexBytes32)>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        limit: Option<u32>,
    },
}

/// Minimal store interface required by `sc-network-statement` gossip.
#[cfg(feature = "std")]
pub trait StatementStore: Send + Sync {
    /// Submit canonical encoded statement bytes from `source`.
    fn submit_encoded(&self, raw: Vec<u8>, source: StatementSource) -> SubmitResult;
    /// Whether the store already holds `hash`.
    fn has_statement(&self, hash: &Hash) -> bool;
    /// Drains newly admitted `(hash, raw_bytes)` ready to propagate to gossip peers.
    fn take_recent_statements(&self) -> Vec<(Hash, Vec<u8>)>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use alloc::vec;

    fn sample_stmt(scope: Scope, channel: Option<Channel>, data: Vec<u8>) -> Statement {
        Statement {
            body: StatementBody {
                author: [0x11; 32],
                scope,
                channel,
                time: 1_700_000_000_000,
                data,
            },
            signer: [0x22; 32],
            signature: StatementSignature::Sr25519([0x33; 64]),
        }
    }

    #[test]
    fn scope_db_keys_are_disjoint() {
        let id = [0xAA; 32];
        let k_pub0 = Scope::Public {
            space: id,
            channel_id: 0,
        }
        .db_key();
        let k_pub1 = Scope::Public {
            space: id,
            channel_id: 1,
        }
        .db_key();
        let k_mod = Scope::Moderation { space: id }.db_key();
        let k_priv = Scope::Private { topic: id }.db_key();
        assert_ne!(k_pub0, k_pub1);
        assert_ne!(k_pub0, k_mod);
        assert_ne!(k_pub0, k_priv);
        assert_ne!(k_mod, k_priv);
    }

    #[test]
    fn decode_canonical_enforces_size_trailing_bytes_and_scope_channel_pairing() {
        let valid_pub = sample_stmt(
            Scope::Public {
                space: [1; 32],
                channel_id: 0,
            },
            None,
            vec![1, 2, 3],
        );
        let raw = valid_pub.encode();
        assert_eq!(Statement::decode_canonical(&raw).unwrap(), valid_pub);

        let mut trailing = raw.clone();
        trailing.push(0);
        assert!(Statement::decode_canonical(&trailing).is_err());

        let pub_with_slot = sample_stmt(
            Scope::Public {
                space: [1; 32],
                channel_id: 0,
            },
            Some([9; 32]),
            vec![1],
        );
        assert!(Statement::decode_canonical(&pub_with_slot.encode()).is_err());

        let mod_without_slot = sample_stmt(Scope::Moderation { space: [1; 32] }, None, vec![1]);
        assert!(Statement::decode_canonical(&mod_without_slot.encode()).is_err());

        let oversized_msg = sample_stmt(
            Scope::Private { topic: [2; 32] },
            None,
            vec![0u8; MAX_MESSAGE_SIZE],
        );
        assert!(Statement::decode_canonical(&oversized_msg.encode()).is_err());

        let slotted_large = sample_stmt(
            Scope::Private { topic: [2; 32] },
            Some([3; 32]),
            vec![0u8; MAX_MESSAGE_SIZE],
        );
        assert!(Statement::decode_canonical(&slotted_large.encode()).is_ok());

        let oversized_record = sample_stmt(
            Scope::Private { topic: [2; 32] },
            Some([3; 32]),
            vec![0u8; MAX_RECORD_SIZE],
        );
        assert!(Statement::decode_canonical(&oversized_record.encode()).is_err());
    }

    #[test]
    fn mod_action_canonical_decode_and_distinct_channels() {
        let rm = ModAction::Remove { target: [0xAB; 32] };
        let ban = ModAction::Ban {
            account: [0xAB; 32],
            active: true,
        };
        assert_ne!(rm.expected_channel(), ban.expected_channel());

        for action in [&rm, &ban] {
            let mut enc = action.encode_payload();
            assert_eq!(ModAction::decode_canonical(&enc).as_ref(), Some(action));
            enc.push(0);
            assert!(ModAction::decode_canonical(&enc).is_none());
        }
        assert!(ModAction::decode_canonical(&[]).is_none());
        assert!(ModAction::decode_canonical(&[0x02, 0x00]).is_none());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn scope_and_filter_json_use_camel_case_and_hex() {
        let scope = Scope::Public {
            space: [0x11; 32],
            channel_id: 7,
        };
        let json = serde_json::to_string(&scope).unwrap();
        assert!(json.contains("\"kind\":\"public\""));
        assert!(json.contains("\"channelId\":7"));
        assert!(json.contains(&alloc::format!("\"0x{}\"", hex::encode([0x11; 32]))));
        let roundtrip: Scope = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, scope);

        let filter = Filter::Scopes {
            scopes: vec![scope],
            authors: Some(vec![HexBytes32([0x22; 32])]),
            since: Some(100),
            before: Some((200, HexBytes32([0x33; 32]))),
            limit: Some(50),
        };
        let fjson = serde_json::to_string(&filter).unwrap();
        let fround: Filter = serde_json::from_str(&fjson).unwrap();
        assert_eq!(fround, filter);
    }
}
