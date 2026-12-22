//! Sans-I/O account messaging engine over `subtensor-statement`.
//!
//! Signs statements directly with Bittensor `sr25519` or `ed25519` wallet keypairs (or a
//! zero-delay `ProxyType::Messaging` delegate), and provides universal zero-setup DMs across
//! all `sr25519`/`ed25519` combinations using Ristretto255 and X25519 ECDH + XChaCha20-Poly1305.

pub mod bridge;
pub mod crypto;
pub mod statement;

pub use bridge::dispatch_json;
pub use crypto::{dm_topic, space_id, verify_signature, DmEnvelope, WalletKey};
pub use statement::{
    build_dm_message, build_public_message, build_public_mod_action, decode_and_verify,
    open_dm_message, open_public_message, open_public_mod_action, sign_statement,
    VerifiedStatement,
};
pub use subtensor_statement::{
    blake2_256, AccountId, Channel, Hash, ModAction, Scope, SpaceId, Statement, StatementBody,
    StatementSignature, Topic, CLOCK_SKEW_MS, CLOCK_SKEW_SECS, MAX_CHANNELS, MAX_MESSAGE_SIZE,
    MAX_MODERATORS, MAX_RECORD_SIZE, REPUBLISH_INTERVAL_SECS, RETENTION_MS, RETENTION_SECS,
    SPACE_MOD_BUDGET, STATEMENT_OVERHEAD,
};

/// Errors returned by the messaging engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    InvalidKey,
    InvalidSignature,
    InvalidPayload(&'static str),
    CryptoFailed,
    Oversized { len: usize, max: usize },
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidKey => write!(f, "invalid messaging key"),
            Self::InvalidSignature => write!(f, "invalid statement signature"),
            Self::InvalidPayload(msg) => write!(f, "invalid payload: {msg}"),
            Self::CryptoFailed => write!(f, "encryption or decryption failed"),
            Self::Oversized { len, max } => {
                write!(f, "encoded statement size {len} exceeds maximum {max}")
            }
        }
    }
}

impl std::error::Error for Error {}
