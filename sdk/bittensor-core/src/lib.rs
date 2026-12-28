//! The chain-defined compute core and native Rust SDK for Bittensor clients.
//!
//! Rust owns the chain-defined pieces (crypto, SCALE, extrinsic payloads,
//! metadata digests) and now also exposes a thin native client and semantic
//! transaction executor over those primitives. Binding crates may reuse the
//! same client or expose only the compute surface to another language.
//!
//! See `sdk/bittensor-core-spec.md` for the full design.

#[cfg(feature = "host")]
pub mod client;
pub mod codec;
pub mod digest;
pub mod error;
pub mod keyfile_env;
#[cfg(feature = "host")]
pub mod keyfiles;
pub mod keys;
pub mod messaging;
pub mod mlkem;
pub mod policy;
#[cfg(feature = "host")]
pub mod pow;
pub mod pq_guest;
#[cfg(feature = "pq-prover")]
pub mod pq_prover;
pub mod runtime;
pub mod signers;
pub mod timelock;
#[cfg(feature = "host")]
pub mod transaction;

#[cfg(feature = "host")]
pub use client::Client;
pub use error::CoreError;
#[cfg(feature = "host")]
pub use transaction::{Executor, IntentCall, Plan, Policy, SignerRole, Spend, Wallet};
