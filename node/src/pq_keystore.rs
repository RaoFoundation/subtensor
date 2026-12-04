//! Unified post-quantum, rotating, and classical consensus keystore, CLI handlers, and RPC methods
//! built directly on Bittensor's **existing** 10 wallet key types (`subtensor-hashed` / `btcli`).
//!
//! Zero separate key type is introduced: every Aura and GRANDPA authority uses one of the exact 8
//! existing PQ/rotating Bittensor wallet profiles (`1, 3, 4, 5, 6, 7, 8, 9`) and its standard
//! `RegistrationDescriptor` and generation-key derivation.
//!
//! # Security Model & Hard Validator Credential Isolation
//!
//! Validator hosts **NEVER** accept or persist spending-wallet or controller-wallet master seeds:
//! - Production key insertion (`node-subtensor key insert` and `author_insertKey` RPC) strictly
//!   rejects raw BIP39 spending-wallet mnemonics and raw 32-byte wallet seeds, accepting **only**
//!   role-scoped consensus session credentials (`pqsession:v1:...`) generated on-host via
//!   `pqConsensus_rotateKeys` / `node-subtensor key generate` or derived one-way offline via
//!   `node-subtensor key derive-session`.
//! - Persisted disk files (`<chain_base_path>/pq-keystore/`, `0700` dir / `0600` files, format
//!   version 2) store only the independently derived role-specific `session_seed_hex` and optional
//!   separate `controller_id` binding — never a spending-wallet master seed. Legacy v1 raw-seed
//!   files are rejected on load.
//! - Aura and GRANDPA credentials are strictly role-isolated (different `authority_id`s, different
//!   session seeds, and cross-role insertion is rejected) and strictly separated from the cold
//!   `ValidatorControllers` identity (`controller_id != authority_id`).
//! - Live `author_insertKey` additionally verifies against finalized chain state that the target
//!   authority ID is neither `Sudo::Key`, nor a funded/active `System::Account`, nor registered in
//!   `HashedAccounts`.

use crate::cli::{
    DeriveConsensusSessionCmd, UnifiedGenerateKeyCmd, UnifiedInsertKeyCmd, UnifiedInspectKeyCmd,
    UnifiedKeySubcommand, UnifiedScheme,
};
use crate::consensus::pq_grandpa::{
    MAX_PQ_GRANDPA_NOTIFICATION_SIZE, PqWarpSyncProof, verify_pq_warp_sync_proof,
};
use bip39::Mnemonic;
use codec::Decode;
use jsonrpsee::{RpcModule, types::ErrorObjectOwned};
use node_subtensor_runtime::opaque::Header;
use parking_lot::RwLock;
use rand_core::{OsRng, RngCore};
use sc_cli::{
    CryptoScheme, SubstrateCli,
    utils::{self as cli_utils, print_from_public, print_from_uri},
    with_crypto_scheme,
};
use sc_keystore::LocalKeystore;
use sc_service::config::{BasePath, KeystoreConfig};
use serde::{Deserialize, Serialize};
use sp_core::Pair as _;
use sp_core::crypto::{ExposeSecret, KeyTypeId, SecretString, Ss58AddressFormat, Ss58Codec};
use sp_keystore::{Error as KeystoreError, Keystore, KeystorePtr};
use sp_runtime::{AccountId32, traits::Header as HeaderT};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subtensor_pq_consensus::{
    AuthorityIdHash, AuthorityWeight, ConsensusKeyProfile, ConsensusRole, GrandpaAuthorityEntry,
    PqAuraPreDigest, PqAuraSeal, PqGrandpaVote, ProofOfPossession, RegistrationDescriptor,
    RoundNumber, STATELESS_KEY_SEARCH_LIMIT, SetId, SignedPqGrandpaVote, descriptor_account_id,
    descriptor_is_off_curve, descriptor_raw_bytes, rejects_legacy_public_keys,
    signing::{
        build_aura_pre_digest_with_base, derive_consensus_session_seed,
        derive_public_key_with_base, dev_master_seed, resolve_wallet_identity,
        sign_aura_seal_with_base, sign_grandpa_vote_with_base, sign_pop_with_base,
    },
};
use zeroize::{Zeroize, Zeroizing};

/// Subdirectory inside the node's chain base path holding persisted role-scoped PQ session keys.
pub const PQ_KEYSTORE_DIR_NAME: &str = "pq-keystore";

/// On-disk session keystore envelope version (`2` = role-scoped consensus session credential only;
/// legacy version `1` raw wallet-seed files are rejected on open).
pub const PERSISTED_SESSION_KEY_VERSION: u8 = 2;

/// Canonical prefix for role-scoped PQ/rotating consensus session credential URIs accepted by
/// `node-subtensor key insert`, `node-subtensor key inspect`, and live `author_insertKey` RPC.
///
/// Format: `pqsession:v1:<aura|gran>:<profile_id>:<64-hex-controller-id|none>:<64-hex-session-seed>`
pub const PQ_SESSION_URI_PREFIX: &str = "pqsession:v1:";

/// Live on-chain safety guard invoked before `author_insertKey` accepts a PQ/rotating session key
/// (rejecting funded accounts, `Sudo::Key`, and `HashedAccounts`-registered spending wallets).
pub type AuthoritySafetyChecker = Arc<dyn Fn(&AuthorityIdHash) -> Result<(), String> + Send + Sync>;

/// On-disk JSON envelope for a single role-scoped validator session credential (never a spending
/// wallet master seed).
#[derive(Serialize, Deserialize)]
struct PersistedSessionKeyFile {
    version: u8,
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    authority_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    controller_id: Option<String>,
    session_seed_hex: String,
}

impl Drop for PersistedSessionKeyFile {
    fn drop(&mut self) {
        self.session_seed_hex.zeroize();
    }
}

/// Validated, parsed role-scoped PQ/rotating consensus session credential.
pub struct ParsedSessionCredential {
    pub role: ConsensusRole,
    pub profile: ConsensusKeyProfile,
    pub controller_id: Option<AuthorityIdHash>,
    pub session_seed: Zeroizing<[u8; 32]>,
    pub authority_id: AuthorityIdHash,
}

/// In-memory entry for a single loaded validator session credential (caching stateless `base_index`).
struct KeyEntry {
    profile: ConsensusKeyProfile,
    base_index: u64,
    descriptor: RegistrationDescriptor,
    controller_id: Option<AuthorityIdHash>,
    session_seed: Zeroizing<[u8; 32]>,
}

/// Thread-safe keystore holding role-isolated PQ and rotating consensus session credentials for
/// Aura & GRANDPA (using Bittensor's existing 8 non-classical wallet profiles).
pub struct PqKeystore {
    dir: Option<PathBuf>,
    entries: RwLock<BTreeMap<(ConsensusRole, AuthorityIdHash), KeyEntry>>,
}

/// JSON-friendly representation of an existing `subtensor_hashed::RegistrationDescriptor`.
///
/// Mirrors the SCALE enum shape expected by both `HashedAccounts::register` and
/// `PqConsensus::rotate_controller_consensus_key`.
pub fn registration_descriptor_to_json(desc: &RegistrationDescriptor) -> serde_json::Value {
    match desc {
        RegistrationDescriptor::Classical(d) => serde_json::json!({
            "Classical": {
                "version": d.version,
                "scheme": match d.scheme {
                    subtensor_pq_consensus::HashedScheme::Sr25519 => "Sr25519",
                    subtensor_pq_consensus::HashedScheme::Ed25519 => "Ed25519",
                },
                "initial_commitment": format!("0x{}", hex::encode(d.initial_commitment)),
            }
        }),
        RegistrationDescriptor::MlDsa65(d) => serde_json::json!({
            "MlDsa65": {
                "version": d.version,
                "algorithm": d.algorithm,
                "initial_commitment": format!("0x{}", hex::encode(d.initial_commitment)),
            }
        }),
        RegistrationDescriptor::Falcon(d) => serde_json::json!({
            "Falcon": {
                "version": d.version,
                "algorithm": d.algorithm,
                "initial_commitment": format!("0x{}", hex::encode(d.initial_commitment)),
            }
        }),
    }
}

/// Public metadata for a session key held by the local node (never contains secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PqKeyInfo {
    /// Consensus role (`Aura` or `Grandpa`).
    pub role: ConsensusRole,
    /// Numeric profile tag (`1, 3, 4, 5, 6, 7, 8, 9`).
    pub profile_id: u8,
    /// Human-readable profile name.
    pub profile: ConsensusKeyProfile,
    /// Permanent 32-byte off-curve session authority ID (`0x`-prefixed hex).
    pub authority_id: String,
    /// SS58 (prefix 42) encoding of `authority_id`.
    pub ss58_address: String,
    /// Optional separate controller account ID (`0x`-prefixed hex) tied to this session key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_id: Option<String>,
    /// Optional SS58 (prefix 42) encoding of `controller_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_ss58: Option<String>,
    /// True iff `authority_id` satisfies `rejects_legacy_public_keys` (always true for session keys).
    pub is_off_curve: bool,
    /// Raw 34-byte (v1) or 66-byte (v2) descriptor hex (matches `Keypair::hashed_descriptor`).
    pub descriptor_hex: String,
    /// Structured `RegistrationDescriptor` JSON (usable in
    /// `PqConsensus::rotate_controller_consensus_key`).
    pub descriptor: serde_json::Value,
}

/// Response returned by `pqConsensus_rotateKeys` (contains only public onboarding material).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatePqKeysResponse {
    /// Newly generated Aura authority onboarding payload.
    pub aura: GeneratedAuthorityPublic,
    /// Newly generated GRANDPA authority onboarding payload.
    pub grandpa: GeneratedAuthorityPublic,
}

/// Public registration bundle for one newly generated or derived validator session credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedAuthorityPublic {
    /// Consensus role (`Aura` or `Grandpa`).
    pub role: ConsensusRole,
    /// Numeric profile tag (`1, 3, 4, 5, 6, 7, 8, 9`).
    pub profile_id: u8,
    /// Profile enum variant.
    pub profile: ConsensusKeyProfile,
    /// Permanent 32-byte off-curve session authority ID (`0x`-prefixed hex).
    pub authority_id: String,
    /// SS58 (prefix 42) encoding of `authority_id`.
    pub ss58_address: String,
    /// Optional separate controller account ID (`0x`-prefixed hex) tied to this session key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_id: Option<String>,
    /// Optional SS58 (prefix 42) encoding of `controller_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_ss58: Option<String>,
    /// True iff `authority_id` satisfies `rejects_legacy_public_keys`.
    pub is_off_curve: bool,
    /// Raw 34-byte (v1) or 66-byte (v2) descriptor hex.
    pub descriptor_hex: String,
    /// Structured `RegistrationDescriptor` JSON.
    pub descriptor: serde_json::Value,
    /// Generation-0 public key (`0x`-prefixed hex).
    pub generation_0_public_key: String,
    /// Generation-0 Proof of Possession for controller key rotation or GRANDPA advance.
    pub proof_of_possession: ProofOfPossession,
}

/// Format a 32-byte authority/wallet ID as a Substrate prefix-42 SS58 address.
pub fn format_ss58_authority_id(authority_id: &AuthorityIdHash) -> String {
    AccountId32::from(*authority_id).to_ss58check_with_version(Ss58AddressFormat::custom(42))
}

/// Parse an account ID from either a Substrate SS58 string or a `0x`-prefixed 32-byte hex string.
pub fn parse_account_id_str(input: &str) -> Result<AuthorityIdHash, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("account ID must not be empty".to_string());
    }
    if trimmed.starts_with("0x")
        || (trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return decode_hex_32(trimmed).map(|z| *z);
    }
    let account = AccountId32::from_ss58check(trimmed)
        .map_err(|e| format!("invalid SS58 or 32-byte hex account ID '{trimmed}': {e}"))?;
    Ok(account.into())
}

/// Encode a role-scoped consensus session credential URI (`pqsession:v1:...`).
///
/// Carries only the independently derived role-specific session seed and optional separate
/// controller binding — never a spending or controller wallet's master seed.
pub fn format_session_uri(
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    controller_id: Option<AuthorityIdHash>,
    session_seed: &[u8; 32],
) -> Zeroizing<String> {
    let role_str = match role {
        ConsensusRole::Aura => "aura",
        ConsensusRole::Grandpa => "gran",
    };
    let ctrl = match controller_id {
        Some(id) => hex::encode(id),
        None => "none".to_string(),
    };
    Zeroizing::new(format!(
        "{PQ_SESSION_URI_PREFIX}{role_str}:{}:{ctrl}:{}",
        profile.as_u8(),
        hex::encode(session_seed)
    ))
}

/// Parse and cryptographically validate a role-scoped consensus session credential URI
/// (`pqsession:v1:<aura|gran>:<profile_id>:<64-hex-controller|none>:<64-hex-session-seed>`).
///
/// Rejects raw BIP39 spending-wallet mnemonics and raw 32-byte wallet seeds so spending master
/// seeds can never be imported into or persisted by a validator host.
pub fn parse_session_uri(uri: &str) -> Result<ParsedSessionCredential, String> {
    let trimmed = uri.trim();
    let Some(rest) = trimmed.strip_prefix(PQ_SESSION_URI_PREFIX) else {
        return Err(
            "refusing to import a raw wallet mnemonic or master seed into validator pq-keystore: \
             spending/controller wallet seeds must never be placed on validator hosts. Use \
             `pqConsensus_rotateKeys`, `node-subtensor key generate`, or offline \
             `node-subtensor key derive-session` and import the resulting `pqsession:v1:...` \
             role-scoped session credential URI."
                .to_string(),
        );
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let [role_str, profile_str, controller_str, seed_str] = parts.as_slice() else {
        return Err(
            "invalid pqsession:v1 URI; expected pqsession:v1:<aura|gran>:<profile_id>:<controller_hex|none>:<session_seed_hex>"
                .to_string(),
        );
    };
    let role = parse_role_str(role_str)?;
    let profile = parse_profile(profile_str)?;
    let controller_id = if controller_str.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(*decode_hex_32(controller_str)?)
    };
    let session_seed = decode_hex_32(seed_str)?;
    let (_base_index, descriptor, _) =
        resolve_wallet_identity(&session_seed, profile).map_err(|e| e.to_string())?;
    if !descriptor_is_off_curve(&descriptor) {
        return Err(
            "consensus session credential must resolve to an off-curve authority ID \
             (`rejects_legacy_public_keys == true`)"
                .to_string(),
        );
    }
    let authority_id = descriptor_account_id(&descriptor);
    if controller_id == Some(authority_id) {
        return Err(
            "controller account ID must be distinct from the consensus session authority ID"
                .to_string(),
        );
    }
    Ok(ParsedSessionCredential {
        role,
        profile,
        controller_id,
        session_seed,
        authority_id,
    })
}

fn opposite_role(role: ConsensusRole) -> ConsensusRole {
    match role {
        ConsensusRole::Aura => ConsensusRole::Grandpa,
        ConsensusRole::Grandpa => ConsensusRole::Aura,
    }
}

impl PqKeystore {
    /// Create an ephemeral in-memory keystore (used in dev mode and tests).
    pub fn new_in_memory() -> Self {
        Self {
            dir: None,
            entries: RwLock::new(BTreeMap::new()),
        }
    }

    /// Open (or create with `0700` permissions) a disk-backed PQ session keystore directory and
    /// load all valid version-2 role-scoped session key files present inside it.
    ///
    /// Legacy version-1 raw wallet-seed files are strictly rejected so spending-wallet master
    /// seeds are never silently kept on validator hosts.
    pub fn open(dir: PathBuf) -> Result<Self, String> {
        ensure_private_dir(&dir)?;
        let keystore = Self {
            dir: Some(dir.clone()),
            entries: RwLock::new(BTreeMap::new()),
        };

        let read_dir = fs::read_dir(&dir).map_err(|e| {
            format!(
                "failed to read pq-keystore directory {}: {e}",
                dir.display()
            )
        })?;
        for entry in read_dir {
            let entry = entry.map_err(|e| format!("failed to read pq-keystore entry: {e}"))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let raw =
                Zeroizing::new(fs::read_to_string(&path).map_err(|e| {
                    format!("failed to read pq-keystore file {}: {e}", path.display())
                })?);
            let parsed: PersistedSessionKeyFile = serde_json::from_str(&raw).map_err(|e| {
                format!(
                    "failed to parse pq-keystore session file {} (legacy raw wallet-seed v1 files \
                     are rejected; rotate onto role-scoped v2 session credentials): {e}",
                    path.display()
                )
            })?;
            if parsed.version != PERSISTED_SESSION_KEY_VERSION {
                return Err(format!(
                    "unsupported pq-keystore file version {} in {} (expected version {} \
                     role-scoped session credential)",
                    parsed.version,
                    path.display(),
                    PERSISTED_SESSION_KEY_VERSION
                ));
            }
            let controller_id = parsed
                .controller_id
                .as_deref()
                .map(parse_account_id_str)
                .transpose()?;
            let session_seed = decode_hex_32(&parsed.session_seed_hex)?;
            let id = keystore.insert_in_memory(
                parsed.role,
                parsed.profile,
                session_seed,
                controller_id,
            )?;
            let expected_hex = format!("0x{}", hex::encode(id));
            if expected_hex != parsed.authority_id {
                return Err(format!(
                    "authority_id mismatch in {}: expected {expected_hex}, found {}",
                    path.display(),
                    parsed.authority_id
                ));
            }
        }
        Ok(keystore)
    }

    /// Insert a validated role-specific off-curve consensus session seed and persist it to disk as
    /// a version-2 [`PersistedSessionKeyFile`] (`0600`).
    pub fn insert_session_seed(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        session_seed: [u8; 32],
        controller_id: Option<AuthorityIdHash>,
    ) -> Result<AuthorityIdHash, String> {
        let seed = Zeroizing::new(session_seed);
        let id = self.insert_in_memory(role, profile, seed.clone(), controller_id)?;
        if let Some(dir) = &self.dir {
            persist_session_key_file(dir, role, profile, id, controller_id, &seed)?;
        }
        Ok(id)
    }

    /// Parse, validate, insert, and persist a role-scoped `pqsession:v1:...` credential URI.
    ///
    /// Rejects raw wallet mnemonics/seeds, role mismatches, profile mismatches, on-curve IDs,
    /// self-controlling IDs, and cross-role Aura/GRANDPA reuse.
    pub fn insert_session_uri(
        &self,
        role: ConsensusRole,
        expected_profile: Option<ConsensusKeyProfile>,
        session_uri: &str,
    ) -> Result<ParsedSessionCredential, String> {
        let parsed = parse_session_uri(session_uri)?;
        if parsed.role != role {
            return Err(format!(
                "session credential role mismatch: URI is scoped to {:?} but insertion requested {:?}",
                parsed.role, role
            ));
        }
        if let Some(expected) = expected_profile
            && parsed.profile != expected
        {
            return Err(format!(
                "session credential profile mismatch: URI is {:?} (profile {}) but --scheme is {:?} (profile {})",
                parsed.profile,
                parsed.profile.as_u8(),
                expected,
                expected.as_u8()
            ));
        }
        self.insert_session_seed(
            role,
            parsed.profile,
            *parsed.session_seed,
            parsed.controller_id,
        )?;
        Ok(parsed)
    }

    /// Parse, validate, insert, and persist a role-scoped `pqsession:v1:...` credential URI whose
    /// derived off-curve `authority_id` equals `expected_id` (used by live `author_insertKey` RPC).
    pub fn insert_session_uri_matching_id(
        &self,
        role: ConsensusRole,
        session_uri: &str,
        expected_id: &AuthorityIdHash,
    ) -> Result<ParsedSessionCredential, String> {
        let parsed = parse_session_uri(session_uri)?;
        if parsed.role != role {
            return Err(format!(
                "session credential role mismatch: URI is scoped to {:?} but RPC requested {:?}",
                parsed.role, role
            ));
        }
        if parsed.authority_id != *expected_id {
            return Err(format!(
                "session credential derives authority ID 0x{}, expected 0x{}",
                hex::encode(parsed.authority_id),
                hex::encode(expected_id)
            ));
        }
        self.insert_session_seed(
            role,
            parsed.profile,
            *parsed.session_seed,
            parsed.controller_id,
        )?;
        Ok(parsed)
    }

    /// Seed deterministic, role-separated, controller-derived off-curve session authorities into
    /// memory for local/dev chains (`pq-dev`, `pq-rotating-dev`, `pq-local`) without touching disk.
    pub fn seed_dev_authority(
        &self,
        suri: &str,
        aura_profile: ConsensusKeyProfile,
        grandpa_profile: ConsensusKeyProfile,
    ) -> Result<(AuthorityIdHash, AuthorityIdHash), String> {
        let controller_seed = dev_master_seed(suri);
        let controller_id = dev_controller_id(suri);
        let (aura_seed, _, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_id,
            ConsensusRole::Aura,
            aura_profile,
            0,
        )
        .map_err(|e| e.to_string())?;
        let (grandpa_seed, _, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_id,
            ConsensusRole::Grandpa,
            grandpa_profile,
            0,
        )
        .map_err(|e| e.to_string())?;
        let aura_id = self.insert_in_memory(
            ConsensusRole::Aura,
            aura_profile,
            aura_seed,
            Some(controller_id),
        )?;
        let grandpa_id = self.insert_in_memory(
            ConsensusRole::Grandpa,
            grandpa_profile,
            grandpa_seed,
            Some(controller_id),
        )?;
        Ok((aura_id, grandpa_id))
    }

    /// Generate a fresh CSPRNG off-curve role-specific consensus session credential (completely
    /// independent of any spending wallet), insert and persist it into this keystore, and return
    /// `(public_bundle, session_uri)`.
    pub fn generate_and_insert_session(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        controller_id: Option<AuthorityIdHash>,
    ) -> Result<(GeneratedAuthorityPublic, Zeroizing<String>), String> {
        if profile.is_classical() {
            return Err(
                "classical Ed25519 does not use pq-keystore session generation".to_string(),
            );
        }
        for _ in 0..STATELESS_KEY_SEARCH_LIMIT {
            let mut session_seed = Zeroizing::new([0u8; 32]);
            OsRng.fill_bytes(session_seed.as_mut());
            let (_, desc, _) =
                resolve_wallet_identity(&session_seed, profile).map_err(|e| e.to_string())?;
            if !descriptor_is_off_curve(&desc) {
                continue;
            }
            let authority_id = descriptor_account_id(&desc);
            if controller_id == Some(authority_id)
                || self.has_key(opposite_role(role), &authority_id)
            {
                continue;
            }
            let inserted_id =
                self.insert_session_seed(role, profile, *session_seed, controller_id)?;
            let public = self.export_generation_0_public(role, inserted_id)?;
            let session_uri = format_session_uri(role, profile, controller_id, &session_seed);
            return Ok((public, session_uri));
        }
        Err("exhausted bounded search while generating off-curve consensus session key".to_string())
    }

    /// Convenience wrapper for generating a host-local session key with no pre-bound controller ID.
    #[cfg(test)]
    pub fn generate_and_insert(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
    ) -> Result<(GeneratedAuthorityPublic, Zeroizing<String>), String> {
        self.generate_and_insert_session(role, profile, None)
    }

    /// Check whether the local keystore holds the session credential for `(role, authority_id)`.
    pub fn has_key(&self, role: ConsensusRole, authority_id: &AuthorityIdHash) -> bool {
        self.entries.read().contains_key(&(role, *authority_id))
    }

    /// Return public info for all session keys currently loaded in the keystore.
    pub fn list_keys(&self) -> Vec<PqKeyInfo> {
        self.entries
            .read()
            .iter()
            .map(|((role, id), entry)| PqKeyInfo {
                role: *role,
                profile_id: entry.profile.as_u8(),
                profile: entry.profile,
                authority_id: format!("0x{}", hex::encode(id)),
                ss58_address: format_ss58_authority_id(id),
                controller_id: entry
                    .controller_id
                    .map(|cid| format!("0x{}", hex::encode(cid))),
                controller_ss58: entry
                    .controller_id
                    .map(|cid| format_ss58_authority_id(&cid)),
                is_off_curve: rejects_legacy_public_keys(id),
                descriptor_hex: format!(
                    "0x{}",
                    hex::encode(descriptor_raw_bytes(&entry.descriptor))
                ),
                descriptor: registration_descriptor_to_json(&entry.descriptor),
            })
            .collect()
    }

    /// Return all loaded `(authority_id, profile)` pairs for a specific consensus role.
    #[allow(dead_code)]
    pub fn local_authorities(
        &self,
        role: ConsensusRole,
    ) -> Vec<(AuthorityIdHash, ConsensusKeyProfile)> {
        self.entries
            .read()
            .iter()
            .filter_map(|((r, id), entry)| {
                if *r == role {
                    Some((*id, entry.profile))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Build the [`PqAuraPreDigest`] for a locally owned Aura validator at `(generation, slot)`.
    pub fn build_aura_pre_digest(
        &self,
        authority_id: &AuthorityIdHash,
        generation: u64,
        slot: u64,
        include_initial_commitment: bool,
    ) -> Result<PqAuraPreDigest, String> {
        let guard = self.entries.read();
        let entry = guard
            .get(&(ConsensusRole::Aura, *authority_id))
            .ok_or_else(|| "Aura authority key not found in pq-keystore".to_string())?;
        build_aura_pre_digest_with_base(
            &entry.session_seed,
            entry.profile,
            entry.base_index,
            *authority_id,
            generation,
            slot,
            include_initial_commitment,
        )
        .map_err(|e| e.to_string())
    }

    /// Sign a [`PqAuraSeal`] using fresh OS CSPRNG hedged randomness.
    pub fn sign_aura_seal(
        &self,
        authority_id: &AuthorityIdHash,
        generation: u64,
        pre_hash: &[u8; 32],
        slot: u64,
        include_fixed_public_key: bool,
    ) -> Result<PqAuraSeal, String> {
        let guard = self.entries.read();
        let entry = guard
            .get(&(ConsensusRole::Aura, *authority_id))
            .ok_or_else(|| "Aura authority key not found in pq-keystore".to_string())?;
        let mut randomness = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *randomness);
        sign_aura_seal_with_base(
            &entry.session_seed,
            entry.profile,
            entry.base_index,
            *authority_id,
            generation,
            pre_hash,
            slot,
            include_fixed_public_key,
            &randomness,
        )
        .map_err(|e| e.to_string())
    }

    /// Sign a [`SignedPqGrandpaVote`] using fresh OS CSPRNG hedged randomness.
    pub fn sign_grandpa_vote<H: codec::Encode, N: codec::Encode>(
        &self,
        authority_id: &AuthorityIdHash,
        generation: u64,
        vote: PqGrandpaVote<H, N>,
        round: RoundNumber,
        set_id: SetId,
        include_public_key: bool,
    ) -> Result<SignedPqGrandpaVote<H, N>, String> {
        let guard = self.entries.read();
        let entry = guard
            .get(&(ConsensusRole::Grandpa, *authority_id))
            .ok_or_else(|| "GRANDPA authority key not found in pq-keystore".to_string())?;
        let mut randomness = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *randomness);
        sign_grandpa_vote_with_base(
            &entry.session_seed,
            entry.profile,
            entry.base_index,
            *authority_id,
            generation,
            vote,
            round,
            set_id,
            include_public_key,
            &randomness,
        )
        .map_err(|e| e.to_string())
    }

    /// Sign a [`ProofOfPossession`] for `(role, authority_id, generation)` using `OsRng`.
    pub fn sign_pop(
        &self,
        role: ConsensusRole,
        authority_id: &AuthorityIdHash,
        generation: u64,
    ) -> Result<ProofOfPossession, String> {
        let guard = self.entries.read();
        let entry = guard
            .get(&(role, *authority_id))
            .ok_or_else(|| "authority key not found in pq-keystore".to_string())?;
        let mut randomness = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *randomness);
        sign_pop_with_base(
            &entry.session_seed,
            role,
            entry.profile,
            entry.base_index,
            *authority_id,
            generation,
            &randomness,
        )
        .map_err(|e| e.to_string())
    }

    fn export_generation_0_public(
        &self,
        role: ConsensusRole,
        authority_id: AuthorityIdHash,
    ) -> Result<GeneratedAuthorityPublic, String> {
        let (profile, descriptor, controller_id, pk_bytes) = {
            let guard = self.entries.read();
            let entry = guard
                .get(&(role, authority_id))
                .ok_or_else(|| "authority key not found in pq-keystore".to_string())?;
            let pk = derive_public_key_with_base(
                &entry.session_seed,
                entry.profile,
                entry.base_index,
                0,
            )
            .map_err(|e| e.to_string())?;
            (
                entry.profile,
                entry.descriptor,
                entry.controller_id,
                pk.into_inner(),
            )
        };
        let pop = self.sign_pop(role, &authority_id, 0)?;
        Ok(GeneratedAuthorityPublic {
            role,
            profile_id: profile.as_u8(),
            profile,
            authority_id: format!("0x{}", hex::encode(authority_id)),
            ss58_address: format_ss58_authority_id(&authority_id),
            controller_id: controller_id.map(|cid| format!("0x{}", hex::encode(cid))),
            controller_ss58: controller_id.map(|cid| format_ss58_authority_id(&cid)),
            is_off_curve: rejects_legacy_public_keys(&authority_id),
            descriptor_hex: format!("0x{}", hex::encode(descriptor_raw_bytes(&descriptor))),
            descriptor: registration_descriptor_to_json(&descriptor),
            generation_0_public_key: format!("0x{}", hex::encode(pk_bytes)),
            proof_of_possession: pop,
        })
    }

    fn insert_in_memory(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        session_seed: Zeroizing<[u8; 32]>,
        controller_id: Option<AuthorityIdHash>,
    ) -> Result<AuthorityIdHash, String> {
        let (base_index, descriptor, _) =
            resolve_wallet_identity(&session_seed, profile).map_err(|e| e.to_string())?;
        if !descriptor_is_off_curve(&descriptor) {
            return Err(
                "consensus session credential must resolve to an off-curve authority ID \
                 (`rejects_legacy_public_keys == true`)"
                    .to_string(),
            );
        }
        let authority_id = descriptor_account_id(&descriptor);
        if controller_id == Some(authority_id) {
            return Err(
                "controller account ID must be distinct from the consensus session authority ID"
                    .to_string(),
            );
        }
        let mut entries = self.entries.write();
        if entries.contains_key(&(opposite_role(role), authority_id)) {
            return Err(format!(
                "refusing to reuse authority ID 0x{} across both Aura and GRANDPA; \
                 derive or generate distinct role-specific session credentials",
                hex::encode(authority_id)
            ));
        }
        entries.insert(
            (role, authority_id),
            KeyEntry {
                profile,
                base_index,
                descriptor,
                controller_id,
                session_seed,
            },
        );
        Ok(authority_id)
    }
}

/// Derive the deterministic separate controller account ID (`Sr25519`) for a dev SURI (`//One`).
pub fn dev_controller_id(suri: &str) -> AuthorityIdHash {
    if let Ok(pair) = sp_core::sr25519::Pair::from_string(suri, None) {
        return pair.public().0;
    }
    let mut buf = b"bittensor/pq-consensus/dev-controller/".to_vec();
    buf.extend_from_slice(suri.as_bytes());
    sp_core::hashing::blake2_256(&buf)
}

/// RPC keystore wrapper passed to `sc_service::spawn_tasks` so standard Substrate RPC calls
/// (`author_insertKey`, `author_hasKey`, `author_hasSessionKeys`) work live for classical keys
/// AND role-scoped PQ/rotating consensus session credentials (`pqsession:v1:...`), while strictly
/// rejecting raw spending-wallet mnemonics/seeds and funded/Sudo/HashedAccounts spending accounts.
pub struct UnifiedRpcKeystore {
    classical: KeystorePtr,
    pq_keystore: Arc<PqKeystore>,
    safety_check: Option<AuthoritySafetyChecker>,
}

impl UnifiedRpcKeystore {
    /// Wrap the classical `KeystorePtr` and [`PqKeystore`] with a live on-chain safety guard
    /// rejecting funded accounts, `Sudo::Key`, and `HashedAccounts`-registered spending wallets.
    pub fn wrap_with_safety_check(
        classical: KeystorePtr,
        pq_keystore: Arc<PqKeystore>,
        safety_check: AuthoritySafetyChecker,
    ) -> KeystorePtr {
        Arc::new(Self {
            classical,
            pq_keystore,
            safety_check: Some(safety_check),
        })
    }

    fn role_for_key_type(key_type: KeyTypeId) -> Option<ConsensusRole> {
        if key_type == sp_runtime::key_types::AURA {
            Some(ConsensusRole::Aura)
        } else if key_type == sp_runtime::key_types::GRANDPA {
            Some(ConsensusRole::Grandpa)
        } else {
            None
        }
    }
}

impl Keystore for UnifiedRpcKeystore {
    fn sr25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::sr25519::Public> {
        self.classical.sr25519_public_keys(key_type)
    }

    fn sr25519_generate_new(
        &self,
        id: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::sr25519::Public, KeystoreError> {
        self.classical.sr25519_generate_new(id, seed)
    }

    fn sr25519_sign(
        &self,
        id: KeyTypeId,
        public: &sp_core::sr25519::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::sr25519::Signature>, KeystoreError> {
        self.classical.sr25519_sign(id, public, msg)
    }

    fn sr25519_vrf_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        data: &sp_core::sr25519::vrf::VrfSignData,
    ) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, KeystoreError> {
        self.classical.sr25519_vrf_sign(key_type, public, data)
    }

    fn sr25519_vrf_pre_output(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        input: &sp_core::sr25519::vrf::VrfInput,
    ) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, KeystoreError> {
        self.classical
            .sr25519_vrf_pre_output(key_type, public, input)
    }

    fn ed25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ed25519::Public> {
        self.classical.ed25519_public_keys(key_type)
    }

    fn ed25519_generate_new(
        &self,
        id: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ed25519::Public, KeystoreError> {
        self.classical.ed25519_generate_new(id, seed)
    }

    fn ed25519_sign(
        &self,
        id: KeyTypeId,
        public: &sp_core::ed25519::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ed25519::Signature>, KeystoreError> {
        self.classical.ed25519_sign(id, public, msg)
    }

    fn ecdsa_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
        self.classical.ecdsa_public_keys(key_type)
    }

    fn ecdsa_generate_new(
        &self,
        id: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ecdsa::Public, KeystoreError> {
        self.classical.ecdsa_generate_new(id, seed)
    }

    fn ecdsa_sign(
        &self,
        id: KeyTypeId,
        public: &sp_core::ecdsa::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ecdsa::Signature>, KeystoreError> {
        self.classical.ecdsa_sign(id, public, msg)
    }

    fn ecdsa_sign_prehashed(
        &self,
        id: KeyTypeId,
        public: &sp_core::ecdsa::Public,
        msg: &[u8; 32],
    ) -> Result<Option<sp_core::ecdsa::Signature>, KeystoreError> {
        self.classical.ecdsa_sign_prehashed(id, public, msg)
    }

    fn insert(&self, key_type: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), ()> {
        if let Some(role) = Self::role_for_key_type(key_type)
            && let Ok(raw_id) = <[u8; 32]>::try_from(public)
        {
            if suri.trim().starts_with(PQ_SESSION_URI_PREFIX) {
                let parsed = match parse_session_uri(suri) {
                    Ok(p) => p,
                    Err(e) => {
                        log::error!(target: "pq-keystore", "author_insertKey rejected: {e}");
                        return Err(());
                    }
                };
                if parsed.role != role || parsed.authority_id != raw_id {
                    log::error!(
                        target: "pq-keystore",
                        "author_insertKey rejected: role or authority_id mismatch (expected {:?} 0x{}, got {:?} 0x{})",
                        role,
                        hex::encode(raw_id),
                        parsed.role,
                        hex::encode(parsed.authority_id),
                    );
                    return Err(());
                }
                if let Some(check) = &self.safety_check
                    && let Err(reason) = check(&raw_id)
                {
                    log::error!(
                        target: "pq-keystore",
                        "author_insertKey rejected for 0x{}: {reason}",
                        hex::encode(raw_id)
                    );
                    return Err(());
                }
                return self
                    .pq_keystore
                    .insert_session_uri_matching_id(role, suri, &raw_id)
                    .map(|_| ())
                    .map_err(|e| {
                        log::error!(target: "pq-keystore", "author_insertKey rejected: {e}");
                    });
            }
            if rejects_legacy_public_keys(&raw_id) {
                log::error!(
                    target: "pq-keystore",
                    "author_insertKey rejected raw wallet mnemonic/seed for PQ/rotating authority 0x{}: \
                     spending-wallet master seeds must never be imported into validator hosts; use \
                     `pqConsensus_rotateKeys` or offline `node-subtensor key derive-session` and \
                     insert its role-scoped `pqsession:v1:...` URI.",
                    hex::encode(raw_id),
                );
                return Err(());
            }
        }
        self.classical.insert(key_type, suri, public)
    }

    fn keys(&self, key_type: KeyTypeId) -> Result<Vec<Vec<u8>>, KeystoreError> {
        let mut keys = self.classical.keys(key_type)?;
        if let Some(role) = Self::role_for_key_type(key_type) {
            for (id, _) in self.pq_keystore.local_authorities(role) {
                keys.push(id.to_vec());
            }
        }
        Ok(keys)
    }

    fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
        let mut classical_checks = Vec::new();
        for (pk, kt) in public_keys {
            if let Some(role) = Self::role_for_key_type(*kt)
                && let Ok(raw_id) = <[u8; 32]>::try_from(pk.as_slice())
            {
                if self.pq_keystore.has_key(role, &raw_id) {
                    continue;
                }
                if rejects_legacy_public_keys(&raw_id) {
                    return false;
                }
            }
            classical_checks.push((pk.clone(), *kt));
        }
        if classical_checks.is_empty() {
            true
        } else {
            self.classical.has_keys(&classical_checks)
        }
    }
}

/// Convert a Bittensor wallet mnemonic (with optional `///passphrase` suffix), raw 32-byte hex
/// seed, or dev SURI (`//Alice`) into the **exact** 32-byte master seed used by `bittensor-core`:
/// - PQ profiles (`4..=9`): 24-word BIP39 `mnemonic.to_seed(passphrase)[..32]` (or 32-B hex seed).
/// - Hashed v1 profiles (`1, 3`): `sr25519::Pair::from_phrase(mnemonic, pass)` mini-seed (or 32-B hex seed).
pub fn secret_to_master_seed(
    secret: &str,
    passphrase: &str,
    profile: ConsensusKeyProfile,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err("secret SURI or mnemonic must not be empty".to_string());
    }
    if trimmed.starts_with("//") {
        return Ok(dev_master_seed(trimmed));
    }
    if trimmed.starts_with("0x")
        || (trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return decode_hex_32(trimmed);
    }
    let (phrase, effective_pass) = if passphrase.is_empty() {
        match trimmed.rsplit_once("///") {
            Some((base, pass)) => (base.trim(), pass),
            None => (trimmed, passphrase),
        }
    } else {
        (trimmed, passphrase)
    };
    let mnemonic = Mnemonic::parse_normalized(phrase)
        .map_err(|e| format!("invalid BIP39 mnemonic, hex seed, or dev SURI: {e}"))?;
    mnemonic_to_master_seed_for_profile(phrase, &mnemonic, effective_pass, profile)
}

fn mnemonic_to_master_seed_for_profile(
    phrase: &str,
    mnemonic: &Mnemonic,
    passphrase: &str,
    profile: ConsensusKeyProfile,
) -> Result<Zeroizing<[u8; 32]>, String> {
    if profile.is_hashed_v1() {
        let pass_opt = (!passphrase.is_empty()).then_some(passphrase);
        let (_, seed) = sp_core::sr25519::Pair::from_phrase(phrase, pass_opt)
            .map_err(|_| "invalid hashed-v1 mnemonic phrase".to_string())?;
        return Ok(Zeroizing::new(seed));
    }
    if profile.is_quantum() {
        if mnemonic.word_count() != 24 {
            return Err(
                "post-quantum wallets require a 24-word mnemonic with 256-bit entropy".to_string(),
            );
        }
        let full_seed = Zeroizing::new(mnemonic.to_seed(passphrase));
        let slice = full_seed
            .get(..32)
            .ok_or_else(|| "BIP39 seed shorter than 32 bytes".to_string())?;
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(slice);
        return Ok(out);
    }
    Err("classical Ed25519 does not use pq-keystore master seed derivation".to_string())
}

/// Parse a wallet key profile from either its numeric ID (`1,3,4,5,6,7,8,9`) or canonical name.
pub fn parse_profile(input: &str) -> Result<ConsensusKeyProfile, String> {
    let normalized = input.trim().to_ascii_lowercase().replace('_', "-");
    if let Ok(tag) = normalized.parse::<u8>() {
        return ConsensusKeyProfile::from_u8(tag)
            .filter(|p| !p.is_classical())
            .ok_or_else(|| {
                format!("unsupported profile id {tag}; expected one of 1, 3, 4, 5, 6, 7, 8, 9")
            });
    }
    ConsensusKeyProfile::from_name(&normalized).ok_or_else(|| {
        format!(
            "unknown profile '{normalized}'; expected one of: \
             rotating-sr25519 (1), rotating-ed25519 (3), rotating-mldsa65 (4), \
             fixed-mldsa65 (5), rotating-falcon512 (6), fixed-falcon512 (7), \
             rotating-falcon1024 (8), fixed-falcon1024 (9)"
        )
    })
}

/// Parse a consensus role string (`"aura"`, `"gran"`, `"grandpa"`, `"1"`, `"2"`).
pub fn parse_role_str(input: &str) -> Result<ConsensusRole, String> {
    match input.trim().to_ascii_lowercase().as_str() {
        "aura" | "1" => Ok(ConsensusRole::Aura),
        "gran" | "grandpa" | "2" => Ok(ConsensusRole::Grandpa),
        other => Err(format!(
            "unknown consensus key type '{other}'; expected 'aura' or 'gran'/'grandpa'"
        )),
    }
}

fn decode_hex_32(input: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let stripped = input.trim().strip_prefix("0x").unwrap_or(input.trim());
    let raw = Zeroizing::new(
        hex::decode(stripped).map_err(|e| format!("invalid 32-byte hex string: {e}"))?,
    );
    if raw.len() != 32 {
        return Err(format!("expected 32 bytes, got {}", raw.len()));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&raw);
    Ok(out)
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| {
        format!(
            "failed to create pq-keystore directory {}: {e}",
            dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            format!(
                "failed to set 0700 permissions on pq-keystore directory {}: {e}",
                dir.display()
            )
        })?;
    }
    Ok(())
}

fn persist_session_key_file(
    dir: &Path,
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    authority_id: AuthorityIdHash,
    controller_id: Option<AuthorityIdHash>,
    session_seed: &Zeroizing<[u8; 32]>,
) -> Result<PathBuf, String> {
    ensure_private_dir(dir)?;
    let role_str = match role {
        ConsensusRole::Aura => "aura",
        ConsensusRole::Grandpa => "grandpa",
    };
    let id_hex = hex::encode(authority_id);
    let file_path = dir.join(format!("{role_str}-{}-{id_hex}.json", profile.as_u8()));
    let envelope = PersistedSessionKeyFile {
        version: PERSISTED_SESSION_KEY_VERSION,
        role,
        profile,
        authority_id: format!("0x{id_hex}"),
        controller_id: controller_id.map(|cid| format!("0x{}", hex::encode(cid))),
        session_seed_hex: format!("0x{}", hex::encode(**session_seed)),
    };
    let serialized = Zeroizing::new(
        serde_json::to_string_pretty(&envelope)
            .map_err(|e| format!("failed to serialize pq-keystore session file: {e}"))?,
    );

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&file_path).map_err(|e| {
        format!(
            "failed to create pq-keystore session file {}: {e}",
            file_path.display()
        )
    })?;
    file.write_all(serialized.as_bytes()).map_err(|e| {
        format!(
            "failed to write pq-keystore session file {}: {e}",
            file_path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            format!(
                "failed to set 0600 permissions on {}: {e}",
                file_path.display()
            )
        })?;
    }
    Ok(file_path)
}

/// Summary returned by `pqConsensus_verifyWarpSyncProof`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedWarpSyncResult {
    /// Active unified GRANDPA authority-set ID after applying all verified transitions.
    pub final_set_id: SetId,
    /// Number of active authorities in the resulting set.
    pub authority_count: usize,
    /// Finalized block number proven by the terminal fragment.
    pub finalized_number: u32,
    /// Finalized block hash (`0x`-prefixed hex).
    pub finalized_hash: String,
}

fn ensure_rpc_safe(ext: &jsonrpsee::Extensions) -> Result<(), ErrorObjectOwned> {
    match ext.get::<sc_rpc_api::DenyUnsafe>() {
        Some(deny) => deny.check_if_safe().map_err(ErrorObjectOwned::from),
        None => Err(ErrorObjectOwned::from(sc_rpc_api::UnsafeRpcError)),
    }
}

fn decode_bounded_hex(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim();
    let stripped = trimmed.strip_prefix("0x").unwrap_or(trimmed);
    let max_hex_len = usize::try_from(MAX_PQ_GRANDPA_NOTIFICATION_SIZE)
        .unwrap_or(1024 * 1024)
        .saturating_mul(2);
    if stripped.len() > max_hex_len {
        return Err(format!(
            "hex payload exceeds maximum allowed size ({max_hex_len} hex chars)"
        ));
    }
    hex::decode(stripped).map_err(|e| format!("invalid hex payload: {e}"))
}

/// Build the `pqConsensus_*` JSON-RPC methods backed by the node's [`PqKeystore`].
pub fn rpc_methods(keystore: Arc<PqKeystore>) -> Result<jsonrpsee::Methods, sc_service::Error> {
    let mut module = RpcModule::new(keystore);

    module
        .register_method("pqConsensus_rotateKeys", |params, ks, ext| {
            ensure_rpc_safe(ext)?;
            let raw_args: Vec<serde_json::Value> = params.parse().map_err(|e| {
                ErrorObjectOwned::owned(
                    -32602,
                    format!("expected [auraProfile, grandpaProfile, optionalController]: {e}"),
                    None::<()>,
                )
            })?;
            let (aura_val, grandpa_val, ctrl_opt) = match raw_args.as_slice() {
                [a, g] => (a, g, None),
                [a, g, c] => (a, g, Some(c)),
                _ => {
                    return Err(invalid_params_err(
                        "expected [auraProfile, grandpaProfile] or [auraProfile, grandpaProfile, controllerAccount]"
                            .to_string(),
                    ));
                }
            };
            let aura_profile = parse_json_profile(aura_val).map_err(invalid_params_err)?;
            let grandpa_profile = parse_json_profile(grandpa_val).map_err(invalid_params_err)?;
            let controller_id = if let Some(ctrl_val) = ctrl_opt
                && !ctrl_val.is_null()
            {
                let ctrl_str = ctrl_val.as_str().ok_or_else(|| {
                    invalid_params_err(
                        "optional controllerAccount must be an SS58 or 0x-hex string".to_string(),
                    )
                })?;
                Some(parse_account_id_str(ctrl_str).map_err(invalid_params_err)?)
            } else {
                None
            };

            let (aura, _aura_uri) = ks
                .generate_and_insert_session(ConsensusRole::Aura, aura_profile, controller_id)
                .map_err(internal_rpc_err)?;
            let (grandpa, _grandpa_uri) = ks
                .generate_and_insert_session(
                    ConsensusRole::Grandpa,
                    grandpa_profile,
                    controller_id,
                )
                .map_err(internal_rpc_err)?;
            Ok::<_, ErrorObjectOwned>(RotatePqKeysResponse { aura, grandpa })
        })
        .map_err(|e| sc_service::Error::Other(e.to_string()))?;

    module
        .register_method("pqConsensus_hasKey", |params, ks, ext| {
            ensure_rpc_safe(ext)?;
            let (role_str, id_hex): (String, String) = params.parse().map_err(|e| {
                ErrorObjectOwned::owned(
                    -32602,
                    format!("expected [role, authorityIdHex]: {e}"),
                    None::<()>,
                )
            })?;
            let role = parse_role_str(&role_str).map_err(invalid_params_err)?;
            let id = decode_hex_32(&id_hex).map_err(invalid_params_err)?;
            Ok::<_, ErrorObjectOwned>(ks.has_key(role, &id))
        })
        .map_err(|e| sc_service::Error::Other(e.to_string()))?;

    module
        .register_method("pqConsensus_listKeys", |_, ks, ext| {
            ensure_rpc_safe(ext)?;
            Ok::<_, ErrorObjectOwned>(ks.list_keys())
        })
        .map_err(|e| sc_service::Error::Other(e.to_string()))?;

    module
        .register_method("pqConsensus_verifyWarpSyncProof", |params, _ks, ext| {
            ensure_rpc_safe(ext)?;
            let (initial_set_id, initial_authorities_hex, proof_hex): (SetId, String, String) =
                params.parse().map_err(|e| {
                    ErrorObjectOwned::owned(
                        -32602,
                        format!(
                            "expected [initialSetId, initialAuthoritiesScaleHex, proofScaleHex]: {e}"
                        ),
                        None::<()>,
                    )
                })?;
            let auth_bytes =
                decode_bounded_hex(&initial_authorities_hex).map_err(invalid_params_err)?;
            let proof_bytes = decode_bounded_hex(&proof_hex).map_err(invalid_params_err)?;
            let initial_authorities =
                Vec::<(GrandpaAuthorityEntry, AuthorityWeight)>::decode(&mut &auth_bytes[..])
                    .map_err(|e| {
                        invalid_params_err(format!("invalid initial authorities SCALE: {e}"))
                    })?;
            let proof = PqWarpSyncProof::<Header>::decode(&mut &proof_bytes[..])
                .map_err(|e| invalid_params_err(format!("invalid PQ warp sync proof SCALE: {e}")))?;
            let (final_set_id, final_authorities, final_header) =
                verify_pq_warp_sync_proof(initial_set_id, &initial_authorities, &proof)
                    .map_err(invalid_params_err)?;
            Ok::<_, ErrorObjectOwned>(VerifiedWarpSyncResult {
                final_set_id,
                authority_count: final_authorities.len(),
                finalized_number: *final_header.number(),
                finalized_hash: format!("0x{}", hex::encode(final_header.hash().as_bytes())),
            })
        })
        .map_err(|e| sc_service::Error::Other(e.to_string()))?;

    Ok(module.into())
}

fn parse_json_profile(val: &serde_json::Value) -> Result<ConsensusKeyProfile, String> {
    if let Some(n) = val.as_u64() {
        let tag = u8::try_from(n).map_err(|_| format!("profile tag out of range: {n}"))?;
        ConsensusKeyProfile::from_u8(tag)
            .filter(|p| !p.is_classical())
            .ok_or_else(|| format!("unsupported profile id {tag}"))
    } else if let Some(s) = val.as_str() {
        parse_profile(s)
    } else {
        Err("profile must be a profile ID (1,3,4,5,6,7,8,9) or profile name string".to_string())
    }
}

fn invalid_params_err(msg: String) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32602, msg, None::<()>)
}

fn internal_rpc_err(msg: String) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32000, msg, None::<()>)
}

#[derive(Debug, clap::Parser)]
struct UpstreamKeyCli {
    #[command(subcommand)]
    cmd: sc_cli::KeySubcommand,
}

/// Execute the unified `node-subtensor key` subcommand, supporting classical (`Sr25519`,
/// `Ed25519`, `Ecdsa`) AND all 8 existing PQ/rotating Bittensor wallet profiles.
pub fn run_unified_key_cmd<C: SubstrateCli>(
    cmd: &UnifiedKeySubcommand,
    cli: &C,
) -> sc_cli::Result<()> {
    match cmd {
        UnifiedKeySubcommand::GenerateNodeKey(forward) => {
            let mut argv = Vec::with_capacity(forward.args.len().saturating_add(2));
            argv.push("key".to_string());
            argv.push("generate-node-key".to_string());
            argv.extend(forward.args.iter().cloned());
            let parsed = <UpstreamKeyCli as clap::Parser>::try_parse_from(argv)
                .map_err(|e| sc_cli::Error::Input(e.to_string()))?;
            parsed.cmd.run(cli)
        }
        UnifiedKeySubcommand::InspectNodeKey(cmd) => cmd.run(),
        UnifiedKeySubcommand::Insert(cmd) => run_unified_insert(cmd, cli),
        UnifiedKeySubcommand::Generate(cmd) => run_unified_generate(cmd),
        UnifiedKeySubcommand::DeriveSession(cmd) => run_derive_session(cmd),
        UnifiedKeySubcommand::Inspect(cmd) => run_unified_inspect(cmd),
    }
}

fn classical_pair_public<P: sp_core::Pair>(
    uri: &str,
    pass: Option<SecretString>,
) -> Result<Vec<u8>, sc_cli::Error> {
    let pair = cli_utils::pair_from_suri::<P>(uri, pass)?;
    Ok(pair.public().as_ref().to_vec())
}

fn run_unified_insert<C: SubstrateCli>(cmd: &UnifiedInsertKeyCmd, cli: &C) -> sc_cli::Result<()> {
    let suri = cli_utils::read_uri(cmd.suri.as_ref())?;
    let base_path = cmd
        .shared_params
        .base_path()?
        .unwrap_or_else(|| BasePath::from_project("", "", &C::executable_name()));
    let chain_id = cmd.shared_params.chain_id(cmd.shared_params.is_dev());
    let chain_spec = cli.load_spec(&chain_id)?;
    let config_dir = base_path.config_dir(chain_spec.id());

    match cmd.scheme.into_classical_or_pq() {
        Ok(classical_scheme) => {
            let (keystore, public) = match cmd.keystore_params.keystore_config(&config_dir)? {
                KeystoreConfig::Path { path, password } => {
                    let public = with_crypto_scheme!(
                        classical_scheme,
                        classical_pair_public(&suri, password.clone())
                    )?;
                    let keystore: KeystorePtr = LocalKeystore::open(path, password)?.into();
                    (keystore, public)
                }
                KeystoreConfig::InMemory => {
                    return Err(sc_cli::Error::Input(
                        "keystore_config did not return a disk path".to_string(),
                    ));
                }
            };
            let key_type = KeyTypeId::try_from(cmd.key_type.as_str())
                .map_err(|_| sc_cli::Error::KeyTypeInvalid)?;
            keystore
                .insert(key_type, &suri, &public[..])
                .map_err(|_| sc_cli::Error::KeystoreOperation)?;
            Ok(())
        }
        Err(pq_profile) => {
            let role = parse_role_str(&cmd.key_type).map_err(sc_cli::Error::Input)?;
            let KeystoreConfig::Path { path, .. } =
                cmd.keystore_params.keystore_config(&config_dir)?
            else {
                return Err(sc_cli::Error::Input(
                    "keystore_config did not return a disk path".to_string(),
                ));
            };
            let pq_dir = path
                .parent()
                .unwrap_or(path.as_path())
                .join(PQ_KEYSTORE_DIR_NAME);
            let ks = PqKeystore::open(pq_dir.clone()).map_err(sc_cli::Error::Input)?;
            let parsed = ks
                .insert_session_uri(role, Some(pq_profile), &suri)
                .map_err(sc_cli::Error::Input)?;
            let ctrl_line = match parsed.controller_id {
                Some(cid) => format!(
                    "\n  controllerId: 0x{}\n  controllerSs58: {}",
                    hex::encode(cid),
                    format_ss58_authority_id(&cid)
                ),
                None => String::new(),
            };
            println!(
                "Inserted {:?} ({:?}, profile={}) role-scoped session credential into {}:\n  authorityId: 0x{}\n  ss58Address: {}\n  isOffCurve: {}{}",
                role,
                pq_profile,
                pq_profile.as_u8(),
                pq_dir.display(),
                hex::encode(parsed.authority_id),
                format_ss58_authority_id(&parsed.authority_id),
                rejects_legacy_public_keys(&parsed.authority_id),
                ctrl_line,
            );
            eprintln!(
                "Security notice: role-scoped consensus session credential persisted (v2); bind \
                 your separate offline controller account via PqConsensus::set_validator_controller \
                 so fee tips and rotation authority remain off this validator host."
            );
            Ok(())
        }
    }
}

/// Offline one-way derivation of a role-specific PQ/rotating consensus session credential
/// (`pqsession:v1:...`) tied to a separate controller wallet identity.
fn derive_controller_account_id_from_secret(
    secret: &str,
    passphrase: &str,
    controller_scheme: UnifiedScheme,
) -> Result<(Zeroizing<[u8; 32]>, AuthorityIdHash), String> {
    match controller_scheme.into_classical_or_pq() {
        Ok(CryptoScheme::Sr25519) => {
            let pass_opt = (!passphrase.is_empty()).then_some(passphrase);
            let (pair, seed) = sp_core::sr25519::Pair::from_string_with_seed(secret, pass_opt)
                .map_err(|_| "invalid Sr25519 controller SURI or mnemonic".to_string())?;
            let master = match seed {
                Some(s) => Zeroizing::new(s),
                None => dev_master_seed(secret),
            };
            Ok((master, pair.public().0))
        }
        Ok(CryptoScheme::Ed25519) => {
            let pass_opt = (!passphrase.is_empty()).then_some(passphrase);
            let (pair, seed) = sp_core::ed25519::Pair::from_string_with_seed(secret, pass_opt)
                .map_err(|_| "invalid Ed25519 controller SURI or mnemonic".to_string())?;
            let master = match seed {
                Some(s) => Zeroizing::new(s),
                None => dev_master_seed(secret),
            };
            Ok((master, pair.public().0))
        }
        Ok(CryptoScheme::Ecdsa) => {
            let pass_opt = (!passphrase.is_empty()).then_some(passphrase);
            let (pair, seed) = sp_core::ecdsa::Pair::from_string_with_seed(secret, pass_opt)
                .map_err(|_| "invalid ECDSA controller SURI or mnemonic".to_string())?;
            let master = match seed {
                Some(s) => Zeroizing::new(s),
                None => dev_master_seed(secret),
            };
            let id = sp_core::hashing::blake2_256(pair.public().as_ref());
            Ok((master, id))
        }
        Err(pq_profile) => {
            let seed = secret_to_master_seed(secret, passphrase, pq_profile)?;
            let (_, desc, _) =
                resolve_wallet_identity(&seed, pq_profile).map_err(|e| e.to_string())?;
            Ok((seed, descriptor_account_id(&desc)))
        }
    }
}

fn run_derive_session(cmd: &DeriveConsensusSessionCmd) -> sc_cli::Result<()> {
    let pq_profile = match cmd.scheme.into_classical_or_pq() {
        Ok(_) => {
            return Err(sc_cli::Error::Input(
                "`key derive-session` requires one of the 8 PQ/rotating wallet profiles \
                 (rotating-sr25519, rotating-ed25519, rotating-mldsa65, fixed-mldsa65, \
                 rotating-falcon512, fixed-falcon512, rotating-falcon1024, fixed-falcon1024)"
                    .to_string(),
            ));
        }
        Err(p) => p,
    };
    let role = parse_role_str(&cmd.key_type).map_err(sc_cli::Error::Input)?;
    let suri = Zeroizing::new(cli_utils::read_uri(cmd.suri.as_ref())?);
    let password = cmd.keystore_params.read_password()?;
    let pass_str = password
        .as_ref()
        .map(|p| p.expose_secret().as_str())
        .unwrap_or("");
    let controller_scheme = cmd.controller_scheme.unwrap_or(cmd.scheme);
    let (controller_seed, derived_controller_id) =
        derive_controller_account_id_from_secret(&suri, pass_str, controller_scheme)
            .map_err(sc_cli::Error::Input)?;
    let controller_id = match cmd.controller.as_deref() {
        Some(ctrl) => parse_account_id_str(ctrl).map_err(sc_cli::Error::Input)?,
        None => derived_controller_id,
    };
    let (session_seed, authority_id, _desc, _base) = derive_consensus_session_seed(
        &controller_seed,
        &controller_id,
        role,
        pq_profile,
        cmd.session_index,
    )
    .map_err(|e| sc_cli::Error::Input(e.to_string()))?;
    let ks = PqKeystore::new_in_memory();
    let inserted = ks
        .insert_session_seed(role, pq_profile, *session_seed, Some(controller_id))
        .map_err(sc_cli::Error::Input)?;
    debug_assert_eq!(inserted, authority_id);
    let public = ks
        .export_generation_0_public(role, authority_id)
        .map_err(sc_cli::Error::Input)?;
    let session_uri = format_session_uri(role, pq_profile, Some(controller_id), &session_seed);

    let output = serde_json::json!({
        "sessionUri": &*session_uri,
        "role": public.role,
        "profileId": public.profile_id,
        "profile": public.profile,
        "sessionIndex": cmd.session_index,
        "controllerId": public.controller_id,
        "controllerSs58": public.controller_ss58,
        "authorityId": public.authority_id,
        "ss58Address": public.ss58_address,
        "isOffCurve": public.is_off_curve,
        "descriptorHex": public.descriptor_hex,
        "descriptor": public.descriptor,
        "generation0PublicKey": public.generation_0_public_key,
        "proofOfPossession": public.proof_of_possession,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(|e| sc_cli::Error::Input(e.to_string()))?
    );
    eprintln!(
        "Security notice: copy ONLY `sessionUri` (`pqsession:v1:...`) to the validator host; \
         keep the controller wallet secret strictly offline."
    );
    Ok(())
}

fn run_unified_generate(cmd: &UnifiedGenerateKeyCmd) -> sc_cli::Result<()> {
    let words = match cmd.words {
        Some(w) if [12, 15, 18, 21, 24].contains(&w) => w,
        Some(_) => {
            return Err(sc_cli::Error::Input(
                "Invalid number of words given for phrase: must be 12/15/18/21/24".into(),
            ));
        }
        None => 12,
    };
    let password = cmd.keystore_params.read_password()?;

    match cmd.scheme.into_classical_or_pq() {
        Ok(classical_scheme) => {
            let entropy_len = match words {
                12 => 16,
                15 => 20,
                18 => 24,
                21 => 28,
                24 => 32,
                _ => {
                    return Err(sc_cli::Error::Input(
                        "Invalid number of words given for phrase: must be 12/15/18/21/24".into(),
                    ));
                }
            };
            let mut entropy = Zeroizing::new(vec![0u8; entropy_len]);
            OsRng.fill_bytes(entropy.as_mut_slice());
            let mnemonic = Mnemonic::from_entropy(entropy.as_slice())
                .map_err(|e| sc_cli::Error::Input(format!("Mnemonic generation failed: {e}")))?;
            let phrase = Zeroizing::new(mnemonic.to_string());
            with_crypto_scheme!(
                classical_scheme,
                print_from_uri(
                    &phrase,
                    password,
                    cmd.network_scheme.network,
                    cmd.output_scheme.output_type,
                )
            );
            Ok(())
        }
        Err(pq_profile) => {
            let ks = PqKeystore::new_in_memory();
            let role = match cmd.key_type.as_deref() {
                Some(kt) => parse_role_str(kt).map_err(sc_cli::Error::Input)?,
                None => ConsensusRole::Aura,
            };
            let controller_id = cmd
                .controller
                .as_deref()
                .map(parse_account_id_str)
                .transpose()
                .map_err(sc_cli::Error::Input)?;
            let (public, session_uri) = ks
                .generate_and_insert_session(role, pq_profile, controller_id)
                .map_err(sc_cli::Error::Input)?;
            let output = serde_json::json!({
                "sessionUri": &*session_uri,
                "role": public.role,
                "profileId": public.profile_id,
                "profile": public.profile,
                "controllerId": public.controller_id,
                "controllerSs58": public.controller_ss58,
                "authorityId": public.authority_id,
                "ss58Address": public.ss58_address,
                "isOffCurve": public.is_off_curve,
                "descriptorHex": public.descriptor_hex,
                "descriptor": public.descriptor,
                "generation0PublicKey": public.generation_0_public_key,
                "proofOfPossession": public.proof_of_possession,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&output)
                    .map_err(|e| sc_cli::Error::Input(e.to_string()))?
            );
            eprintln!(
                "Security notice: generated a standalone role-scoped consensus session credential \
                 (`pqsession:v1:...`) with no link to any spending wallet. Use distinct session \
                 credentials for Aura vs. GRANDPA and bind a separate cold ValidatorControllers \
                 account for fee tips and rotation."
            );
            Ok(())
        }
    }
}

fn inspect_pq_role(
    seed: &[u8; 32],
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    controller_id: Option<AuthorityIdHash>,
    generation: u64,
) -> Result<serde_json::Value, sc_cli::Error> {
    let (base_index, descriptor, _) =
        resolve_wallet_identity(seed, profile).map_err(|e| sc_cli::Error::Input(e.into()))?;
    let authority_id = descriptor_account_id(&descriptor);
    let pk = derive_public_key_with_base(seed, profile, base_index, generation)
        .map_err(|e| sc_cli::Error::Input(e.into()))?;
    let mut randomness = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *randomness);
    let pop = sign_pop_with_base(
        seed,
        role,
        profile,
        base_index,
        authority_id,
        generation,
        &randomness,
    )
    .map_err(|e| sc_cli::Error::Input(e.into()))?;
    Ok(serde_json::json!({
        "role": role,
        "profileId": profile.as_u8(),
        "profile": profile,
        "generation": generation,
        "controllerId": controller_id.map(|cid| format!("0x{}", hex::encode(cid))),
        "controllerSs58": controller_id.map(|cid| format_ss58_authority_id(&cid)),
        "authorityId": format!("0x{}", hex::encode(authority_id)),
        "ss58Address": format_ss58_authority_id(&authority_id),
        "isOffCurve": rejects_legacy_public_keys(&authority_id),
        "descriptorHex": format!("0x{}", hex::encode(descriptor_raw_bytes(&descriptor))),
        "descriptor": registration_descriptor_to_json(&descriptor),
        "publicKey": format!("0x{}", hex::encode(pk.as_slice())),
        "proofOfPossession": pop,
    }))
}

fn run_unified_inspect(cmd: &UnifiedInspectKeyCmd) -> sc_cli::Result<()> {
    let uri = Zeroizing::new(cli_utils::read_uri(cmd.uri.as_ref())?);
    let password = cmd.keystore_params.read_password()?;

    match cmd.scheme.into_classical_or_pq() {
        Ok(classical_scheme) => {
            if cmd.public {
                with_crypto_scheme!(
                    classical_scheme,
                    print_from_public(
                        &uri,
                        cmd.network_scheme.network,
                        cmd.output_scheme.output_type,
                    )
                )?;
            } else {
                with_crypto_scheme!(
                    classical_scheme,
                    print_from_uri(
                        &uri,
                        password,
                        cmd.network_scheme.network,
                        cmd.output_scheme.output_type,
                    )
                );
            }
            Ok(())
        }
        Err(pq_profile) => {
            if cmd.public {
                let raw = parse_account_id_str(&uri).map_err(sc_cli::Error::Input)?;
                let output = serde_json::json!({
                    "authorityId": format!("0x{}", hex::encode(raw)),
                    "ss58Address": format_ss58_authority_id(&raw),
                    "isOffCurvePqId": rejects_legacy_public_keys(&raw),
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&output)
                        .map_err(|e| sc_cli::Error::Input(e.to_string()))?
                );
                return Ok(());
            }
            let parsed = parse_session_uri(&uri).map_err(sc_cli::Error::Input)?;
            if parsed.profile != pq_profile {
                return Err(sc_cli::Error::Input(format!(
                    "session credential profile mismatch: URI is {:?} but --scheme is {:?}",
                    parsed.profile, pq_profile
                )));
            }
            if let Some(kt) = cmd.key_type.as_deref() {
                let requested_role = parse_role_str(kt).map_err(sc_cli::Error::Input)?;
                if parsed.role != requested_role {
                    return Err(sc_cli::Error::Input(format!(
                        "session credential role mismatch: URI is scoped to {:?} but --key-type is {:?}",
                        parsed.role, requested_role
                    )));
                }
            }
            let output = inspect_pq_role(
                &parsed.session_seed,
                parsed.role,
                parsed.profile,
                parsed.controller_id,
                cmd.generation,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&output)
                    .map_err(|e| sc_cli::Error::Input(e.to_string()))?
            );
            Ok(())
        }
    }
}

impl UnifiedScheme {
    /// Classify a CLI `--scheme` argument as either a classical Substrate [`CryptoScheme`] or one
    /// of the 8 existing PQ/rotating Bittensor wallet profiles.
    pub fn into_classical_or_pq(self) -> Result<CryptoScheme, ConsensusKeyProfile> {
        match self {
            UnifiedScheme::Sr25519 => Ok(CryptoScheme::Sr25519),
            UnifiedScheme::Ed25519 => Ok(CryptoScheme::Ed25519),
            UnifiedScheme::Ecdsa => Ok(CryptoScheme::Ecdsa),
            UnifiedScheme::RotatingSr25519 => Err(ConsensusKeyProfile::RotatingSr25519),
            UnifiedScheme::RotatingEd25519 => Err(ConsensusKeyProfile::RotatingEd25519),
            UnifiedScheme::RotatingMlDsa65 => Err(ConsensusKeyProfile::RotatingMlDsa65),
            UnifiedScheme::FixedMlDsa65 => Err(ConsensusKeyProfile::FixedMlDsa65),
            UnifiedScheme::RotatingFalcon512 => Err(ConsensusKeyProfile::RotatingFalcon512),
            UnifiedScheme::FixedFalcon512 => Err(ConsensusKeyProfile::FixedFalcon512),
            UnifiedScheme::RotatingFalcon1024 => Err(ConsensusKeyProfile::RotatingFalcon1024),
            UnifiedScheme::FixedFalcon1024 => Err(ConsensusKeyProfile::FixedFalcon1024),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use codec::Encode;
    use sp_keystore::testing::MemoryKeystore;
    use subtensor_pq_consensus::{
        AuraAuthorityEntry, AuthorityRecord, PQ_AND_ROTATING_PROFILES,
        descriptor_initial_commitment, key_commitment,
        signing::{derive_descriptor, sign_grandpa_vote},
        verify_aura_seal_entry, verify_grandpa_vote_entry, verify_pop,
    };

    /// Golden vectors computed directly by `bittensor_core::Keypair::create_from_mnemonic` on the
    /// canonical 24-word test phrase, proving bit-for-bit equality between `btcli` wallet mnemonics
    /// and `node-subtensor` keystore derivation across all 8 non-classical wallet types.
    #[test]
    fn mnemonic_derivation_matches_btcli_bittensor_core_bit_for_bit() {
        const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        let expected: &[(ConsensusKeyProfile, &str)] = &[
            (
                ConsensusKeyProfile::RotatingSr25519,
                "64d89dd9c1cc93153b0cc5da1acec0e705532bd0618c73254a8a0171ba42eb20",
            ),
            (
                ConsensusKeyProfile::RotatingEd25519,
                "4b3792ccc13bab34542e58daf6b9a8df06629cc71fecab000b44461b01ef6e50",
            ),
            (
                ConsensusKeyProfile::RotatingMlDsa65,
                "6a5d7aeb69015e323b30f0af8c6f42ba2c048163c856a6cf4eb0f7ef31627633",
            ),
            (
                ConsensusKeyProfile::FixedMlDsa65,
                "288c0263d18a509aeec96c0f03e83703a8ff4c08fb509c7110530f1f463c038b",
            ),
            (
                ConsensusKeyProfile::FixedFalcon512,
                "582b9b84aec4e0c0fdc2e5ea69e3fba7bc7206209d7f52053d0674dc0c2f961b",
            ),
            (
                ConsensusKeyProfile::RotatingFalcon512,
                "522292ccbca1b28bc4fd9be7fe3891be67d03bcf6422e9bac20fbc4adff1cdff",
            ),
            (
                ConsensusKeyProfile::FixedFalcon1024,
                "d594ea564007571e5431cb6cf551f95cd75b05dfd33ea2a495137c19d206ce3c",
            ),
            (
                ConsensusKeyProfile::RotatingFalcon1024,
                "34d9d46b86fc0b2717d34034c813807201ea8d20ed293dcfaecdf561506d91ad",
            ),
        ];
        for &(profile, expected_hex) in expected {
            let seed = secret_to_master_seed(PHRASE, "", profile).unwrap();
            let (_, desc, _) = resolve_wallet_identity(&seed, profile).unwrap();
            let controller_id = descriptor_account_id(&desc);
            assert_eq!(
                hex::encode(controller_id),
                expected_hex,
                "btcli mnemonic mismatch for {profile:?}"
            );
            // Offline one-way session derivation yields distinct Aura and GRANDPA session seeds
            // and off-curve authority IDs distinct from the controller wallet.
            let (aura_seed, aura_id, _, _) = derive_consensus_session_seed(
                &seed,
                &controller_id,
                ConsensusRole::Aura,
                profile,
                0,
            )
            .unwrap();
            let (gp_seed, gp_id, _, _) = derive_consensus_session_seed(
                &seed,
                &controller_id,
                ConsensusRole::Grandpa,
                profile,
                0,
            )
            .unwrap();
            assert_ne!(*aura_seed, *seed);
            assert_ne!(*gp_seed, *seed);
            assert_ne!(aura_id, controller_id);
            assert_ne!(gp_id, controller_id);
            assert_ne!(aura_id, gp_id);
            assert!(rejects_legacy_public_keys(&aura_id));
            assert!(rejects_legacy_public_keys(&gp_id));
        }
    }

    #[test]
    fn disk_keystore_persists_with_0600_and_signs_all_eight_profiles() {
        let mut nonce_bytes = [0u8; 8];
        OsRng.fill_bytes(&mut nonce_bytes);
        let dir =
            std::env::temp_dir().join(format!("subtensor-pq-ks-test-{}", hex::encode(nonce_bytes)));
        let controller_id = [0xABu8; 32];

        {
            let ks = PqKeystore::open(dir.clone()).unwrap();
            for (idx, profile) in PQ_AND_ROTATING_PROFILES.iter().copied().enumerate() {
                let (pub_aura, aura_uri) = ks
                    .generate_and_insert_session(ConsensusRole::Aura, profile, Some(controller_id))
                    .unwrap();
                let (pub_gp, gp_uri) = ks
                    .generate_and_insert_session(
                        ConsensusRole::Grandpa,
                        profile,
                        Some(controller_id),
                    )
                    .unwrap();
                assert!(pub_aura.is_off_curve);
                assert!(pub_gp.is_off_curve);
                assert!(aura_uri.starts_with(PQ_SESSION_URI_PREFIX));
                assert!(gp_uri.starts_with(PQ_SESSION_URI_PREFIX));
                assert!(verify_pop(&pub_aura.proof_of_possession));
                assert!(verify_pop(&pub_gp.proof_of_possession));

                let aura_id_bytes = decode_hex_32(&pub_aura.authority_id).unwrap();
                let gp_id_bytes = decode_hex_32(&pub_gp.authority_id).unwrap();
                assert_ne!(*aura_id_bytes, *gp_id_bytes);
                assert_ne!(*aura_id_bytes, controller_id);
                assert_ne!(*gp_id_bytes, controller_id);
                assert!(rejects_legacy_public_keys(&aura_id_bytes));
                assert!(rejects_legacy_public_keys(&gp_id_bytes));
                assert!(ks.has_key(ConsensusRole::Aura, &aura_id_bytes));
                assert!(ks.has_key(ConsensusRole::Grandpa, &gp_id_bytes));

                let parsed_aura = parse_session_uri(&aura_uri).unwrap();
                let parsed_gp = parse_session_uri(&gp_uri).unwrap();
                let desc = derive_descriptor(&parsed_aura.session_seed, profile).unwrap();
                let gp_desc = derive_descriptor(&parsed_gp.session_seed, profile).unwrap();

                let pre = ks
                    .build_aura_pre_digest(&aura_id_bytes, 0, (idx as u64) + 1, true)
                    .unwrap();
                assert_eq!(pre.initial_commitment.is_some(), profile.is_rotating());
                let pre_hash = [idx as u8; 32];
                let unreg_seal = ks
                    .sign_aura_seal(&aura_id_bytes, 0, &pre_hash, pre.slot, true)
                    .unwrap();
                assert!(verify_aura_seal_entry(
                    &AuraAuthorityEntry::UnregisteredOffCurve {
                        authority_id: *aura_id_bytes,
                    },
                    &pre_hash,
                    pre.slot,
                    &unreg_seal
                ));
                let seal = ks
                    .sign_aura_seal(&aura_id_bytes, 0, &pre_hash, pre.slot, false)
                    .unwrap();
                let aura_rec = AuthorityRecord {
                    authority_id: *aura_id_bytes,
                    descriptor: desc,
                    generation: 0,
                    current_commitment: descriptor_initial_commitment(&desc),
                    active_public_key: if profile.is_fixed_quantum() {
                        Some(pub_aura.proof_of_possession.public_key.clone())
                    } else {
                        None
                    },
                    next_commitment: None,
                };
                assert!(verify_aura_seal_entry(
                    &AuraAuthorityEntry::Registered(aura_rec),
                    &pre_hash,
                    pre.slot,
                    &seal
                ));

                let gp_pop = ks
                    .sign_pop(ConsensusRole::Grandpa, &gp_id_bytes, 0)
                    .unwrap();
                assert!(verify_pop(&gp_pop));
                let gp_rec = AuthorityRecord {
                    authority_id: *gp_id_bytes,
                    descriptor: gp_desc,
                    generation: 0,
                    current_commitment: key_commitment(profile, gp_pop.public_key.as_slice())
                        .unwrap(),
                    active_public_key: Some(gp_pop.public_key),
                    next_commitment: gp_pop.next_commitment,
                };
                let vote = PqGrandpaVote {
                    kind: subtensor_pq_consensus::PqGrandpaVoteKind::Precommit,
                    target_hash: [0x55u8; 32],
                    target_number: 42u32,
                };
                let signed = ks
                    .sign_grandpa_vote(&gp_id_bytes, 0, vote, 7, 1, false)
                    .unwrap();
                assert!(verify_grandpa_vote_entry(
                    &GrandpaAuthorityEntry::Registered(gp_rec),
                    7,
                    1,
                    &signed
                ));
                let unreg_signed = ks
                    .sign_grandpa_vote(&gp_id_bytes, 0, vote, 7, 1, true)
                    .unwrap();
                assert!(verify_grandpa_vote_entry(
                    &GrandpaAuthorityEntry::UnregisteredOffCurve {
                        authority_id: *gp_id_bytes,
                    },
                    7,
                    1,
                    &unreg_signed
                ));
            }
        }

        let reloaded = PqKeystore::open(dir.clone()).unwrap();
        assert_eq!(reloaded.list_keys().len(), 16);
        assert!(
            reloaded
                .list_keys()
                .iter()
                .all(|k| k.controller_id.as_deref()
                    == Some("0xabababababababababababababababababababababababababababababababab"))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
                // Confirm persisted files use v2 `session_seed_hex` and NEVER legacy `seed_hex`.
                let contents = fs::read_to_string(entry.path()).unwrap();
                assert!(contents.contains("\"version\": 2"));
                assert!(contents.contains("\"session_seed_hex\""));
                assert!(!contents.contains("\"seed_hex\""));
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_raw_spending_seeds_v1_files_cross_role_and_unsafe_accounts() {
        const SPENDING_PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";

        let ks = PqKeystore::new_in_memory();
        // 1. Raw BIP39 spending mnemonic and raw hex seed MUST be rejected!
        assert!(
            ks.insert_session_uri(
                ConsensusRole::Aura,
                Some(ConsensusKeyProfile::RotatingMlDsa65),
                SPENDING_PHRASE,
            )
            .is_err()
        );
        assert!(
            ks.insert_session_uri(
                ConsensusRole::Aura,
                Some(ConsensusKeyProfile::FixedMlDsa65),
                "0x1111111111111111111111111111111111111111111111111111111111111111",
            )
            .is_err()
        );
        assert!(
            ks.insert_session_uri(
                ConsensusRole::Aura,
                Some(ConsensusKeyProfile::FixedMlDsa65),
                "//Alice",
            )
            .is_err()
        );

        // 2. Role-scoped Aura session credential CANNOT be inserted for GRANDPA, and same
        //    authority ID CANNOT be reused across both Aura and GRANDPA.
        let controller_seed =
            secret_to_master_seed(SPENDING_PHRASE, "", ConsensusKeyProfile::RotatingMlDsa65)
                .unwrap();
        let (_, ctrl_desc, _) =
            resolve_wallet_identity(&controller_seed, ConsensusKeyProfile::RotatingMlDsa65)
                .unwrap();
        let controller_id = descriptor_account_id(&ctrl_desc);
        let (aura_seed, aura_id, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_id,
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
        )
        .unwrap();
        let aura_uri = format_session_uri(
            ConsensusRole::Aura,
            ConsensusKeyProfile::RotatingMlDsa65,
            Some(controller_id),
            &aura_seed,
        );
        assert!(
            ks.insert_session_uri(
                ConsensusRole::Grandpa,
                Some(ConsensusKeyProfile::RotatingMlDsa65),
                &aura_uri,
            )
            .is_err()
        );
        assert!(
            ks.insert_session_uri(
                ConsensusRole::Aura,
                Some(ConsensusKeyProfile::FixedMlDsa65),
                &aura_uri,
            )
            .is_err()
        );
        ks.insert_session_uri(
            ConsensusRole::Aura,
            Some(ConsensusKeyProfile::RotatingMlDsa65),
            &aura_uri,
        )
        .unwrap();
        // Attempting to reuse the exact same `aura_seed` as GRANDPA MUST fail!
        assert!(
            ks.insert_session_seed(
                ConsensusRole::Grandpa,
                ConsensusKeyProfile::RotatingMlDsa65,
                *aura_seed,
                Some(controller_id),
            )
            .is_err()
        );
        // Self-controlling credential (`controller_id == authority_id`) MUST fail!
        let self_ctrl_uri = format_session_uri(
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingMlDsa65,
            Some(aura_id),
            &aura_seed,
        );
        assert!(parse_session_uri(&self_ctrl_uri).is_err());

        // 3. Legacy v1 raw-seed keystore file on disk MUST be rejected by `PqKeystore::open`!
        let mut nonce_bytes = [0u8; 8];
        OsRng.fill_bytes(&mut nonce_bytes);
        let legacy_dir = std::env::temp_dir().join(format!(
            "subtensor-pq-ks-legacy-v1-{}",
            hex::encode(nonce_bytes)
        ));
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("aura-4-legacy.json"),
            r#"{"version":1,"role":"Aura","profile":"RotatingMlDsa65","authority_id":"0x00","seed_hex":"0x1111111111111111111111111111111111111111111111111111111111111111"}"#,
        )
        .unwrap();
        assert!(PqKeystore::open(legacy_dir.clone()).is_err());
        let _ = fs::remove_dir_all(&legacy_dir);
    }

    #[test]
    fn unified_rpc_keystore_routes_classical_and_role_scoped_session_credentials_live() {
        let classical: KeystorePtr = Arc::new(MemoryKeystore::new());
        let pq = Arc::new(PqKeystore::new_in_memory());
        let blocked_id = Arc::new(RwLock::new(None::<AuthorityIdHash>));
        let blocked_check = Arc::clone(&blocked_id);
        let unified = UnifiedRpcKeystore::wrap_with_safety_check(
            classical.clone(),
            pq.clone(),
            Arc::new(move |id| {
                if *blocked_check.read() == Some(*id) {
                    Err("flagged as funded/Sudo spending account".to_string())
                } else {
                    Ok(())
                }
            }),
        );

        // 1. Standard classical Sr25519 Aura & Ed25519 GRANDPA insert/has_keys work identically.
        let sr_pair = sp_core::sr25519::Pair::from_string("//Alice", None).unwrap();
        let ed_pair = sp_core::ed25519::Pair::from_string("//Alice", None).unwrap();
        unified
            .insert(
                sp_runtime::key_types::AURA,
                "//Alice",
                sr_pair.public().as_ref(),
            )
            .unwrap();
        unified
            .insert(
                sp_runtime::key_types::GRANDPA,
                "//Alice",
                ed_pair.public().as_ref(),
            )
            .unwrap();
        assert!(unified.has_keys(&[
            (sr_pair.public().0.to_vec(), sp_runtime::key_types::AURA),
            (ed_pair.public().0.to_vec(), sp_runtime::key_types::GRANDPA),
        ]));
        assert!(pq.list_keys().is_empty());

        // 2. Raw wallet SURI/mnemonic for an off-curve PQ ID MUST be rejected by author_insertKey!
        let controller_seed = dev_master_seed("//Bob");
        let controller_id = dev_controller_id("//Bob");
        let raw_spending_id = descriptor_account_id(
            &derive_descriptor(&controller_seed, ConsensusKeyProfile::FixedMlDsa65).unwrap(),
        );
        assert!(
            unified
                .insert(sp_runtime::key_types::AURA, "//Bob", &raw_spending_id)
                .is_err()
        );

        // 3. Role-scoped session credentials (`pqsession:v1:...`) succeed cleanly!
        let (aura_seed, pq_aura_id, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_id,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
        )
        .unwrap();
        let (gp_seed, pq_gp_id, _, _) = derive_consensus_session_seed(
            &controller_seed,
            &controller_id,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingFalcon1024,
            0,
        )
        .unwrap();
        let aura_uri = format_session_uri(
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
            Some(controller_id),
            &aura_seed,
        );
        let gp_uri = format_session_uri(
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingFalcon1024,
            Some(controller_id),
            &gp_seed,
        );

        // Cross-role insertion rejected.
        assert!(
            unified
                .insert(sp_runtime::key_types::GRANDPA, &aura_uri, &pq_aura_id)
                .is_err()
        );
        // Live on-chain safety check rejecting funded/Sudo account works!
        *blocked_id.write() = Some(pq_aura_id);
        assert!(
            unified
                .insert(sp_runtime::key_types::AURA, &aura_uri, &pq_aura_id)
                .is_err()
        );
        *blocked_id.write() = None;

        // Genuine unfunded role-scoped session credentials succeed!
        unified
            .insert(sp_runtime::key_types::AURA, &aura_uri, &pq_aura_id)
            .unwrap();
        unified
            .insert(sp_runtime::key_types::GRANDPA, &gp_uri, &pq_gp_id)
            .unwrap();

        assert!(pq.has_key(ConsensusRole::Aura, &pq_aura_id));
        assert!(pq.has_key(ConsensusRole::Grandpa, &pq_gp_id));
        assert!(unified.has_keys(&[
            (sr_pair.public().0.to_vec(), sp_runtime::key_types::AURA),
            (pq_gp_id.to_vec(), sp_runtime::key_types::GRANDPA),
        ]));
        assert!(unified.has_keys(&[
            (pq_aura_id.to_vec(), sp_runtime::key_types::AURA),
            (pq_gp_id.to_vec(), sp_runtime::key_types::GRANDPA),
        ]));
    }

    #[test]
    fn parse_profile_accepts_all_ids_and_names() {
        for profile in PQ_AND_ROTATING_PROFILES {
            assert_eq!(
                parse_profile(&profile.as_u8().to_string()).unwrap(),
                profile
            );
        }
        assert_eq!(
            parse_profile("rotating-mldsa65").unwrap(),
            ConsensusKeyProfile::RotatingMlDsa65
        );
        assert_eq!(
            parse_profile("fixed-falcon-1024").unwrap(),
            ConsensusKeyProfile::FixedFalcon1024
        );
        assert_eq!(
            parse_profile("rotating-sr25519").unwrap(),
            ConsensusKeyProfile::RotatingSr25519
        );
        assert!(parse_profile("10").is_err());
        assert!(parse_profile("invalid").is_err());
    }

    #[test]
    fn rpc_methods_enforce_deny_unsafe_fail_closed_and_verify_warp_sync() {
        use crate::consensus::pq_grandpa::{PqGrandpaJustification, PqWarpSyncFragment};
        use jsonrpsee::{
            Extensions, MethodCallback,
            types::{Id, Params},
        };
        use sp_core::H256;
        use sp_runtime::Digest;
        use subtensor_pq_consensus::PqGrandpaVoteKind;

        let ks = Arc::new(PqKeystore::new_in_memory());
        let methods = rpc_methods(ks.clone()).unwrap();

        let invoke_sync = |name: &str, raw_params: Option<&str>, ext: Extensions| {
            let cb = methods.method(name).unwrap();
            let MethodCallback::Sync(func) = cb else {
                panic!("expected sync RPC callback for {name}");
            };
            let params = Params::new(raw_params);
            func(Id::Number(1), params, usize::MAX, ext)
        };

        for (method, params) in [
            (
                "pqConsensus_rotateKeys",
                Some(r#"["mldsa65","falcon1024"]"#),
            ),
            ("pqConsensus_listKeys", None),
            (
                "pqConsensus_hasKey",
                Some(
                    r#"["aura","0x0000000000000000000000000000000000000000000000000000000000000000"]"#,
                ),
            ),
            ("pqConsensus_verifyWarpSyncProof", Some(r#"[0,"0x","0x"]"#)),
        ] {
            let resp = invoke_sync(method, params, Extensions::new());
            assert!(
                !resp.is_success(),
                "{method} must fail closed when DenyUnsafe extension is absent"
            );
        }
        assert!(ks.list_keys().is_empty());

        let mut deny_ext = Extensions::new();
        deny_ext.insert(sc_rpc_api::DenyUnsafe::Yes);
        for (method, params) in [
            (
                "pqConsensus_rotateKeys",
                Some(r#"["mldsa65","falcon1024"]"#),
            ),
            ("pqConsensus_listKeys", None),
            (
                "pqConsensus_hasKey",
                Some(
                    r#"["aura","0x0000000000000000000000000000000000000000000000000000000000000000"]"#,
                ),
            ),
            ("pqConsensus_verifyWarpSyncProof", Some(r#"[0,"0x","0x"]"#)),
        ] {
            let resp = invoke_sync(method, params, deny_ext.clone());
            assert!(
                !resp.is_success(),
                "{method} must reject external callers under DenyUnsafe::Yes"
            );
        }
        assert!(ks.list_keys().is_empty());

        let mut allow_ext = Extensions::new();
        allow_ext.insert(sc_rpc_api::DenyUnsafe::No);

        let rotate_resp = invoke_sync(
            "pqConsensus_rotateKeys",
            Some(r#"["rotating-mldsa65","fixed-falcon1024"]"#),
            allow_ext.clone(),
        );
        assert!(rotate_resp.is_success());
        let rotate_json: serde_json::Value = serde_json::from_str(rotate_resp.as_result()).unwrap();
        let rotated: RotatePqKeysResponse =
            serde_json::from_value(rotate_json.get("result").unwrap().clone()).unwrap();
        assert!(rotated.aura.is_off_curve);
        assert!(rotated.grandpa.is_off_curve);
        assert_eq!(ks.list_keys().len(), 2);

        // Optional 3rd controller parameter binds the controller identity into both generated
        // session credentials and surfaces it in `pqConsensus_listKeys`.
        let controller_id = dev_controller_id("//Alice");
        let controller_hex = format!("0x{}", hex::encode(controller_id));
        let rotate_bound_params = format!(
            r#"["fixed-mldsa65","rotating-falcon1024","{}"]"#,
            controller_hex
        );
        let rotate_bound_resp = invoke_sync(
            "pqConsensus_rotateKeys",
            Some(&rotate_bound_params),
            allow_ext.clone(),
        );
        assert!(rotate_bound_resp.is_success());
        let rotate_bound_json: serde_json::Value =
            serde_json::from_str(rotate_bound_resp.as_result()).unwrap();
        let rotated_bound: RotatePqKeysResponse =
            serde_json::from_value(rotate_bound_json.get("result").unwrap().clone()).unwrap();
        assert_eq!(
            rotated_bound.aura.controller_id.as_deref(),
            Some(controller_hex.as_str())
        );
        assert_eq!(
            rotated_bound.grandpa.controller_id.as_deref(),
            Some(controller_hex.as_str())
        );
        assert_ne!(rotated_bound.aura.authority_id, controller_hex);
        assert_ne!(rotated_bound.grandpa.authority_id, controller_hex);
        assert_eq!(ks.list_keys().len(), 4);

        let list_resp = invoke_sync("pqConsensus_listKeys", None, allow_ext.clone());
        assert!(list_resp.is_success());
        assert!(list_resp.as_result().contains(&controller_hex));

        let has_params = format!(r#"["aura","{}"]"#, rotated.aura.authority_id);
        let has_resp = invoke_sync("pqConsensus_hasKey", Some(&has_params), allow_ext.clone());
        assert!(has_resp.is_success());
        let has_json: serde_json::Value = serde_json::from_str(has_resp.as_result()).unwrap();
        assert_eq!(has_json.get("result"), Some(&serde_json::Value::Bool(true)));

        let seed = [77u8; 32];
        let descriptor = derive_descriptor(&seed, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let auths = vec![(
            GrandpaAuthorityEntry::UnregisteredOffCurve {
                authority_id: descriptor_account_id(&descriptor),
            },
            1u64,
        )];
        let hdr = Header::new(
            42,
            H256::zero(),
            H256::zero(),
            H256::repeat_byte(1),
            Digest::default(),
        );
        let h = hdr.hash();
        let pc = sign_grandpa_vote(
            &seed,
            ConsensusKeyProfile::FixedMlDsa65,
            0,
            PqGrandpaVote {
                kind: PqGrandpaVoteKind::Precommit,
                target_hash: h,
                target_number: 42u32,
            },
            1,
            0,
            true,
            &[9u8; 32],
        )
        .unwrap();
        let proof = PqWarpSyncProof {
            fragments: vec![PqWarpSyncFragment {
                header: hdr,
                justification: PqGrandpaJustification {
                    round: 1,
                    set_id: 0,
                    target_hash: h,
                    target_number: 42,
                    precommits: vec![pc],
                    votes_ancestries: Vec::new(),
                },
                next_authorities: None,
            }],
            is_finished: true,
        };
        let warp_params = format!(
            r#"[0,"0x{}","0x{}"]"#,
            hex::encode(auths.encode()),
            hex::encode(proof.encode())
        );
        let warp_resp = invoke_sync(
            "pqConsensus_verifyWarpSyncProof",
            Some(&warp_params),
            allow_ext,
        );
        assert!(warp_resp.is_success());
        let warp_json: serde_json::Value = serde_json::from_str(warp_resp.as_result()).unwrap();
        let verified: VerifiedWarpSyncResult =
            serde_json::from_value(warp_json.get("result").unwrap().clone()).unwrap();
        assert_eq!(verified.final_set_id, 0);
        assert_eq!(verified.authority_count, 1);
        assert_eq!(verified.finalized_number, 42);
        assert_eq!(
            verified.finalized_hash,
            format!("0x{}", hex::encode(h.as_bytes()))
        );
    }

    #[test]
    fn unified_key_cli_parses_classical_and_all_pq_schemes_identically() {
        use crate::cli::{Cli, Subcommand, UnifiedKeySubcommand, UnifiedScheme};
        use clap::Parser;

        let cli_sr = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "insert",
            "--scheme",
            "Sr25519",
            "--key-type",
            "aura",
            "--suri",
            "//Alice",
        ])
        .unwrap();
        assert!(matches!(
            cli_sr.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::Insert(cmd)))
                if cmd.scheme == UnifiedScheme::Sr25519 && cmd.key_type == "aura"
        ));

        let cli_pq_aura = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "insert",
            "--scheme",
            "fixed-mldsa65",
            "--key-type",
            "aura",
            "--suri",
            "//One",
        ])
        .unwrap();
        assert!(matches!(
            cli_pq_aura.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::Insert(cmd)))
                if cmd.scheme == UnifiedScheme::FixedMlDsa65 && cmd.key_type == "aura"
        ));

        let cli_pq_gran = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "insert",
            "--scheme",
            "rotating-falcon1024",
            "--key-type",
            "gran",
            "--suri",
            "//Charlie",
        ])
        .unwrap();
        assert!(matches!(
            cli_pq_gran.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::Insert(cmd)))
                if cmd.scheme == UnifiedScheme::RotatingFalcon1024 && cmd.key_type == "gran"
        ));

        let cli_gen = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "generate",
            "--scheme",
            "mldsa65",
            "--key-type",
            "aura",
            "--controller",
            "0x1111111111111111111111111111111111111111111111111111111111111111",
        ])
        .unwrap();
        assert!(matches!(
            cli_gen.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::Generate(cmd)))
                if cmd.scheme == UnifiedScheme::FixedMlDsa65 && cmd.controller.is_some()
        ));

        let cli_derive = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "derive-session",
            "--scheme",
            "rotating-falcon1024",
            "--key-type",
            "gran",
            "--controller-scheme",
            "fixed-mldsa65",
            "--session-index",
            "3",
            "--suri",
            "//Alice",
        ])
        .unwrap();
        assert!(matches!(
            cli_derive.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::DeriveSession(cmd)))
                if cmd.scheme == UnifiedScheme::RotatingFalcon1024
                    && cmd.key_type == "gran"
                    && cmd.controller_scheme == Some(UnifiedScheme::FixedMlDsa65)
                    && cmd.session_index == 3
        ));

        let cli_insp = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "inspect",
            "--scheme",
            "rotating-mldsa65",
            "--key-type",
            "gran",
            "--generation",
            "2",
            "//One",
        ])
        .unwrap();
        assert!(matches!(
            cli_insp.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::Inspect(cmd)))
                if cmd.scheme == UnifiedScheme::RotatingMlDsa65 && cmd.generation == 2
        ));
    }

    #[test]
    fn dev_authority_and_rotate_keys_separate_aura_and_grandpa_identities() {
        let ks = PqKeystore::new_in_memory();
        let (aura_id, grandpa_id) = ks
            .seed_dev_authority(
                "//One",
                ConsensusKeyProfile::FixedMlDsa65,
                ConsensusKeyProfile::FixedMlDsa65,
            )
            .unwrap();
        assert_ne!(
            aura_id, grandpa_id,
            "seed_dev_authority must derive distinct Aura and GRANDPA session identities"
        );

        let (rot_aura, _) = ks
            .generate_and_insert(ConsensusRole::Aura, ConsensusKeyProfile::RotatingMlDsa65)
            .unwrap();
        let (rot_grandpa, _) = ks
            .generate_and_insert(ConsensusRole::Grandpa, ConsensusKeyProfile::RotatingMlDsa65)
            .unwrap();
        assert_ne!(
            rot_aura.authority_id, rot_grandpa.authority_id,
            "freshly generated Aura and GRANDPA session wallets must be distinct"
        );
    }
}
