//! Sans-I/O account messaging engine over `subtensor-statement`.

pub mod bridge;
pub(crate) mod crypto;
pub(crate) mod statement;

pub use bridge::dispatch_json;
pub use crypto::{dm_topic, group_topic, verify_signature, DmEnvelope, GroupEnvelope, WalletKey};
pub use statement::{
    build_dm_message, build_group_message, build_public_message, build_public_mod_action,
    build_self_record, decode_and_verify, open_dm_message, open_group_message,
    open_public_mod_action, open_self_record, profile_topic, self_record_topic, sign_statement,
    slot_id, space_meta_topic, VerifiedStatement,
};
pub use subtensor_statement::{
    blake2_256, AccountId, Channel, Hash, ModAction, Scope, SpaceId, Statement, StatementBody,
    StatementSignature, Topic, CLOCK_SKEW_MS, CLOCK_SKEW_SECS, MAX_MESSAGE_SIZE, MAX_RECORD_SIZE,
    RETENTION_MS, RETENTION_SECS, SPACE_MOD_BUDGET, STATEMENT_OVERHEAD,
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
