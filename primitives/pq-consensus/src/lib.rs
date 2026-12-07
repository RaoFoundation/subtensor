//! Unified post-quantum, rotating, and classical Aura and GRANDPA authority primitives
//! covering all 11 Bittensor wallet/key types:
//! - Classical (3): `Sr25519`, `Ed25519`, `Ecdsa`
//! - Fixed PQ (3): `FixedMlDsa65` (5), `FixedFalcon512` (7), `FixedFalcon1024` (9)
//! - Rotating (5): `RotatingSr25519` (1), `RotatingEd25519` (3), `RotatingMlDsa65` (4),
//!   `RotatingFalcon512` (6), `RotatingFalcon1024` (8)

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod aura;
pub mod falcon;
pub mod grandpa;
pub mod mldsa65;
pub mod rotating;

#[cfg(feature = "std")]
pub use aura::AuthorityPair as AuraAuthorityPair;
pub use aura::{AuthorityId as AuraAuthorityId, AuthoritySignature as AuraAuthoritySignature};
pub use grandpa::{
    AuthorityId as GrandpaAuthorityId, AuthoritySignature as GrandpaAuthoritySignature,
};
pub use rotating::{
    ALL_PROFILES, CLASSICAL_PROFILES, ConsensusKeyProfile, PQ_AND_ROTATING_PROFILES,
    RotatingAuthorityId,
};
pub use subtensor_hashed::mldsa::rejects_legacy_public_keys;
