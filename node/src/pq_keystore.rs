//! Unified post-quantum, rotating, and classical consensus keystore, CLI handlers, and RPC methods.
//!
//! Manages Bittensor chain validator keys across all PQ and rotating wallet/key families:
//! - Rotating classical (`RotatingSr25519 = 1`, `RotatingEd25519 = 3`)
//! - Fixed quantum (`FixedMlDsa65 = 5`, `FixedFalcon512 = 7`, `FixedFalcon1024 = 9`)
//! - Quantum rotating (`RotatingMlDsa65 = 4`, `RotatingFalcon512 = 6`, `RotatingFalcon1024 = 8`)
//!
//! Secret master seeds are stored in memory inside `Zeroizing<[u8; 32]>` and persisted on disk
//! under `<chain_base_path>/pq-keystore/` with `0600` POSIX permissions.
//!
//! [`UnifiedRpcKeystore`] wraps Substrate's standard `Keystore` passed to `sc_service::spawn_tasks`
//! so standard `author_insertKey`, `author_hasKey`, and `author_hasSessionKeys` work live (no
//! restart required) for classical AND all 8 PQ/rotating validator profiles.

use crate::cli::{
    UnifiedGenerateKeyCmd, UnifiedInsertKeyCmd, UnifiedInspectKeyCmd, UnifiedKeySubcommand,
    UnifiedScheme,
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
use sp_core::crypto::{ExposeSecret, KeyTypeId, SecretString, Ss58AddressFormat, Ss58Codec};
use sp_keystore::{Error as KeystoreError, Keystore, KeystorePtr};
use sp_runtime::{AccountId32, traits::Header as HeaderT};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subtensor_pq_consensus::{
    AuthorityIdHash, AuthorityWeight, ConsensusDescriptor, ConsensusKeyProfile, ConsensusRole,
    GrandpaAuthorityEntry, PQ_AND_ROTATING_PROFILES, PqAuraPreDigest, PqAuraSeal, PqGrandpaVote,
    ProofOfPossession, RoundNumber, SetId, SignedPqGrandpaVote, rejects_legacy_public_keys,
    signing::{
        build_aura_pre_digest_with_base, derive_public_key_with_base, dev_master_seed,
        resolve_off_curve_identity, sign_aura_seal_with_base, sign_grandpa_vote_with_base,
        sign_pop_with_base,
    },
};
use zeroize::{Zeroize, Zeroizing};

/// Subdirectory inside the node's chain base path holding persisted PQ/rotating consensus keys.
pub const PQ_KEYSTORE_DIR_NAME: &str = "pq-keystore";

/// On-disk JSON envelope for a single validator consensus master seed.
#[derive(Serialize, Deserialize)]
struct PersistedKeyFile {
    version: u8,
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    authority_id: String,
    seed_hex: String,
}

impl Drop for PersistedKeyFile {
    fn drop(&mut self) {
        self.seed_hex.zeroize();
    }
}

/// In-memory entry for a single loaded validator consensus key (caching off-curve `base_index`).
struct KeyEntry {
    profile: ConsensusKeyProfile,
    base_index: u64,
    descriptor: ConsensusDescriptor,
    master_seed: Zeroizing<[u8; 32]>,
}

/// Thread-safe keystore holding PQ and rotating consensus validator keys for Aura and GRANDPA.
pub struct PqKeystore {
    dir: Option<PathBuf>,
    entries: RwLock<BTreeMap<(ConsensusRole, AuthorityIdHash), KeyEntry>>,
}

/// Public metadata for a key held by the local node (never contains secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PqKeyInfo {
    /// Consensus role (`Aura` or `Grandpa`).
    pub role: ConsensusRole,
    /// Numeric profile tag (`1, 3, 4, 5, 6, 7, 8, 9`).
    pub profile_id: u8,
    /// Human-readable profile name.
    pub profile: ConsensusKeyProfile,
    /// Permanent 32-byte authority identity hash (`0x`-prefixed hex).
    pub authority_id: String,
    /// SS58 (prefix 42) encoding of the 32-byte authority ID for `AdminUtils` extrinsics.
    pub ss58_address: String,
    /// Immutable consensus descriptor.
    pub descriptor: ConsensusDescriptor,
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

/// Public registration bundle for one newly generated validator consensus key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedAuthorityPublic {
    /// Consensus role (`Aura` or `Grandpa`).
    pub role: ConsensusRole,
    /// Numeric profile tag (`1, 3, 4, 5, 6, 7, 8, 9`).
    pub profile_id: u8,
    /// Profile enum variant.
    pub profile: ConsensusKeyProfile,
    /// Permanent 32-byte authority identity hash (`0x`-prefixed hex).
    pub authority_id: String,
    /// SS58 (prefix 42) encoding of the 32-byte authority ID for `AdminUtils` extrinsics.
    pub ss58_address: String,
    /// Immutable consensus descriptor.
    pub descriptor: ConsensusDescriptor,
    /// Generation-0 public key (`0x`-prefixed hex).
    pub generation_0_public_key: String,
    /// Generation-0 Proof of Possession for on-chain registration or controller key rotation.
    pub proof_of_possession: ProofOfPossession,
}

/// Format a 32-byte consensus authority ID as a Substrate prefix-42 SS58 address.
pub fn format_ss58_authority_id(authority_id: &AuthorityIdHash) -> String {
    AccountId32::from(*authority_id).to_ss58check_with_version(Ss58AddressFormat::custom(42))
}

impl PqKeystore {
    /// Create an ephemeral in-memory PQ keystore (used in dev mode and tests).
    pub fn new_in_memory() -> Self {
        Self {
            dir: None,
            entries: RwLock::new(BTreeMap::new()),
        }
    }

    /// Open (or create with `0700` permissions) a disk-backed PQ keystore directory and load all
    /// valid key files present inside it.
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
            let parsed: PersistedKeyFile = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse pq-keystore file {}: {e}", path.display()))?;
            if parsed.version != subtensor_pq_consensus::CONSENSUS_KEY_VERSION {
                return Err(format!(
                    "unsupported pq-keystore file version {} in {}",
                    parsed.version,
                    path.display()
                ));
            }
            let seed = decode_hex_32(&parsed.seed_hex)?;
            let id = keystore.insert_in_memory(parsed.role, parsed.profile, seed)?;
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

    /// Insert a raw 32-byte master seed for `(role, profile)` and persist to disk if configured.
    pub fn insert_seed(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        master_seed: [u8; 32],
    ) -> Result<AuthorityIdHash, String> {
        let seed = Zeroizing::new(master_seed);
        let id = self.insert_in_memory(role, profile, seed.clone())?;
        if let Some(dir) = &self.dir {
            persist_key_file(dir, role, profile, id, &seed)?;
        }
        Ok(id)
    }

    /// Parse a Bittensor 24/12-word BIP39 mnemonic, raw 32-byte hex seed, or dev SURI (`//Alice`)
    /// and insert it into the keystore.
    pub fn insert_from_secret(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        secret: &str,
        passphrase: &str,
    ) -> Result<AuthorityIdHash, String> {
        let seed = secret_to_master_seed(secret, passphrase)?;
        self.insert_seed(role, profile, *seed)
    }

    /// Insert a PQ/rotating key from `secret` when the caller supplies the target 32-byte
    /// off-curve `expected_id` (used by standard `author_insertKey` RPC).
    ///
    /// Probes all 8 PQ/rotating profiles to find the unique profile whose derived off-curve
    /// `authority_id` equals `expected_id`, then inserts and persists it live.
    pub fn insert_from_secret_matching_id(
        &self,
        role: ConsensusRole,
        secret: &str,
        passphrase: &str,
        expected_id: &AuthorityIdHash,
    ) -> Result<ConsensusKeyProfile, String> {
        if !rejects_legacy_public_keys(expected_id) {
            return Err("expected_id is not an off-curve PQ/rotating authority ID".to_string());
        }
        let seed = secret_to_master_seed(secret, passphrase)?;
        for profile in PQ_AND_ROTATING_PROFILES {
            let Ok((base_index, descriptor, _)) = resolve_off_curve_identity(&seed, role, profile)
            else {
                continue;
            };
            let derived_id = descriptor.authority_id();
            if derived_id == *expected_id {
                self.entries.write().insert(
                    (role, derived_id),
                    KeyEntry {
                        profile,
                        base_index,
                        descriptor,
                        master_seed: seed.clone(),
                    },
                );
                if let Some(dir) = &self.dir {
                    persist_key_file(dir, role, profile, derived_id, &seed)?;
                }
                return Ok(profile);
            }
        }
        Err(format!(
            "secret does not match expected off-curve authority ID 0x{} under any PQ/rotating profile",
            hex::encode(expected_id)
        ))
    }

    /// Seed a deterministic development authority (`//One`, `//Two`, `//Three`, `//Bob`, `//Charlie`)
    /// into memory (without overwriting disk keys) for local/dev chains.
    pub fn seed_dev_authority(
        &self,
        suri: &str,
        aura_profile: ConsensusKeyProfile,
        grandpa_profile: ConsensusKeyProfile,
    ) -> Result<(AuthorityIdHash, AuthorityIdHash), String> {
        let seed = dev_master_seed(suri);
        let aura_id = self.insert_in_memory(ConsensusRole::Aura, aura_profile, seed.clone())?;
        let grandpa_id = self.insert_in_memory(ConsensusRole::Grandpa, grandpa_profile, seed)?;
        Ok((aura_id, grandpa_id))
    }

    /// Generate a fresh BIP39 mnemonic (default 24 words) using `OsRng`, insert its derived key
    /// into this keystore, and return `(public_bundle, mnemonic_phrase)`.
    pub fn generate_and_insert(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
    ) -> Result<(GeneratedAuthorityPublic, Zeroizing<String>), String> {
        self.generate_and_insert_with_words(role, profile, 24, "")
    }

    /// Generate a fresh BIP39 mnemonic with `words` (12, 15, 18, 21, or 24) and optional
    /// passphrase, insert its derived key, and return `(public_bundle, mnemonic_phrase)`.
    pub fn generate_and_insert_with_words(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        words: usize,
        passphrase: &str,
    ) -> Result<(GeneratedAuthorityPublic, Zeroizing<String>), String> {
        let entropy_len = match words {
            12 => 16,
            15 => 20,
            18 => 24,
            21 => 28,
            24 => 32,
            _ => {
                return Err(
                    "invalid number of words for phrase: must be 12, 15, 18, 21, or 24".to_string(),
                );
            }
        };
        let mut entropy = Zeroizing::new(vec![0u8; entropy_len]);
        OsRng.fill_bytes(entropy.as_mut_slice());
        let mnemonic = Mnemonic::from_entropy(entropy.as_slice())
            .map_err(|e| format!("failed to generate BIP39 mnemonic: {e}"))?;
        let phrase = Zeroizing::new(mnemonic.to_string());
        let seed = mnemonic_to_master_seed(&mnemonic, passphrase)?;
        let authority_id = self.insert_seed(role, profile, *seed)?;
        let public = self.export_generation_0_public(role, authority_id)?;
        Ok((public, phrase))
    }

    /// Check whether the local keystore holds the private seed for `(role, authority_id)`.
    pub fn has_key(&self, role: ConsensusRole, authority_id: &AuthorityIdHash) -> bool {
        self.entries.read().contains_key(&(role, *authority_id))
    }

    /// Return public info for all keys currently loaded in the keystore.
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
                descriptor: entry.descriptor,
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
    ) -> Result<PqAuraPreDigest, String> {
        let guard = self.entries.read();
        let entry = guard
            .get(&(ConsensusRole::Aura, *authority_id))
            .ok_or_else(|| "Aura authority key not found in pq-keystore".to_string())?;
        build_aura_pre_digest_with_base(
            &entry.master_seed,
            entry.profile,
            entry.base_index,
            *authority_id,
            generation,
            slot,
        )
        .map_err(|e| e.to_string())
    }

    /// Sign a [`PqAuraSeal`] using fresh OS CSPRNG hedged randomness.
    ///
    /// Pass `include_fixed_public_key = true` for unregistered stateless fixed quantum authorities
    /// and `false` for pre-registered authorities.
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
            &entry.master_seed,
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
    ///
    /// Pass `include_fixed_public_key = true` for unregistered stateless fixed quantum authorities
    /// and `false` for registered authorities.
    pub fn sign_grandpa_vote<H: codec::Encode, N: codec::Encode>(
        &self,
        authority_id: &AuthorityIdHash,
        generation: u64,
        vote: PqGrandpaVote<H, N>,
        round: RoundNumber,
        set_id: SetId,
        include_fixed_public_key: bool,
    ) -> Result<SignedPqGrandpaVote<H, N>, String> {
        let guard = self.entries.read();
        let entry = guard
            .get(&(ConsensusRole::Grandpa, *authority_id))
            .ok_or_else(|| "GRANDPA authority key not found in pq-keystore".to_string())?;
        let mut randomness = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *randomness);
        sign_grandpa_vote_with_base(
            &entry.master_seed,
            entry.profile,
            entry.base_index,
            *authority_id,
            generation,
            vote,
            round,
            set_id,
            include_fixed_public_key,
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
            &entry.master_seed,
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
        let (profile, descriptor, pk_bytes) = {
            let guard = self.entries.read();
            let entry = guard
                .get(&(role, authority_id))
                .ok_or_else(|| "authority key not found in pq-keystore".to_string())?;
            let pk = derive_public_key_with_base(
                &entry.master_seed,
                role,
                entry.profile,
                entry.base_index,
                0,
            )
            .map_err(|e| e.to_string())?;
            (entry.profile, entry.descriptor, pk.into_inner())
        };
        let pop = self.sign_pop(role, &authority_id, 0)?;
        Ok(GeneratedAuthorityPublic {
            role,
            profile_id: profile.as_u8(),
            profile,
            authority_id: format!("0x{}", hex::encode(authority_id)),
            ss58_address: format_ss58_authority_id(&authority_id),
            descriptor,
            generation_0_public_key: format!("0x{}", hex::encode(pk_bytes)),
            proof_of_possession: pop,
        })
    }

    fn insert_in_memory(
        &self,
        role: ConsensusRole,
        profile: ConsensusKeyProfile,
        master_seed: Zeroizing<[u8; 32]>,
    ) -> Result<AuthorityIdHash, String> {
        let (base_index, descriptor, _) =
            resolve_off_curve_identity(&master_seed, role, profile).map_err(|e| e.to_string())?;
        let authority_id = descriptor.authority_id();
        self.entries.write().insert(
            (role, authority_id),
            KeyEntry {
                profile,
                base_index,
                descriptor,
                master_seed,
            },
        );
        Ok(authority_id)
    }
}

/// RPC keystore wrapper passed to `sc_service::spawn_tasks` so standard Substrate RPC calls
/// (`author_insertKey`, `author_hasKey`, `author_hasSessionKeys`) work live for BOTH classical
/// `Sr25519`/`Ed25519` keys and all 8 off-curve PQ/rotating consensus profiles.
pub struct UnifiedRpcKeystore {
    classical: KeystorePtr,
    pq_keystore: Arc<PqKeystore>,
}

impl UnifiedRpcKeystore {
    /// Wrap the classical Substrate `KeystorePtr` together with the node's [`PqKeystore`].
    pub fn wrap(classical: KeystorePtr, pq_keystore: Arc<PqKeystore>) -> KeystorePtr {
        Arc::new(Self {
            classical,
            pq_keystore,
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
            && rejects_legacy_public_keys(&raw_id)
        {
            return self
                .pq_keystore
                .insert_from_secret_matching_id(role, suri, "", &raw_id)
                .map(|_| ())
                .map_err(|_| ());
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
                && rejects_legacy_public_keys(&raw_id)
            {
                if !self.pq_keystore.has_key(role, &raw_id) {
                    return false;
                }
            } else {
                classical_checks.push((pk.clone(), *kt));
            }
        }
        if classical_checks.is_empty() {
            true
        } else {
            self.classical.has_keys(&classical_checks)
        }
    }
}

/// Convert a Bittensor BIP39 mnemonic (with optional `///passphrase` suffix), raw 32-byte hex
/// seed, or dev SURI (`//Alice`) into a zeroizing 32-byte master seed.
pub fn secret_to_master_seed(
    secret: &str,
    passphrase: &str,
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
    mnemonic_to_master_seed(&mnemonic, effective_pass)
}

fn mnemonic_to_master_seed(
    mnemonic: &Mnemonic,
    passphrase: &str,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let full_seed = Zeroizing::new(mnemonic.to_seed(passphrase));
    let slice = full_seed
        .get(..32)
        .ok_or_else(|| "BIP39 seed shorter than 32 bytes".to_string())?;
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(slice);
    Ok(out)
}

/// Parse a consensus key profile from either its numeric ID (`1,3,4,5,6,7,8,9`) or canonical name.
pub fn parse_profile(input: &str) -> Result<ConsensusKeyProfile, String> {
    let normalized = input.trim().to_ascii_lowercase().replace('_', "-");
    if let Ok(tag) = normalized.parse::<u8>() {
        return ConsensusKeyProfile::from_u8(tag)
            .filter(|p| !p.is_classical())
            .ok_or_else(|| {
                format!("unsupported profile id {tag}; expected one of 1, 3, 4, 5, 6, 7, 8, 9")
            });
    }
    match normalized.as_str() {
        "rotating-sr25519" => Ok(ConsensusKeyProfile::RotatingSr25519),
        "rotating-ed25519" => Ok(ConsensusKeyProfile::RotatingEd25519),
        "rotating-mldsa65" | "rotating-ml-dsa-65" => Ok(ConsensusKeyProfile::RotatingMlDsa65),
        "fixed-mldsa65" | "fixed-ml-dsa-65" | "mldsa65" | "ml-dsa-65" => {
            Ok(ConsensusKeyProfile::FixedMlDsa65)
        }
        "rotating-falcon512" | "rotating-falcon-512" => Ok(ConsensusKeyProfile::RotatingFalcon512),
        "fixed-falcon512" | "fixed-falcon-512" | "falcon512" | "falcon-512" => {
            Ok(ConsensusKeyProfile::FixedFalcon512)
        }
        "rotating-falcon1024" | "rotating-falcon-1024" => {
            Ok(ConsensusKeyProfile::RotatingFalcon1024)
        }
        "fixed-falcon1024" | "fixed-falcon-1024" | "falcon1024" | "falcon-1024" => {
            Ok(ConsensusKeyProfile::FixedFalcon1024)
        }
        other => Err(format!(
            "unknown profile '{other}'; expected one of: \
             rotating-sr25519 (1), rotating-ed25519 (3), rotating-mldsa65 (4), \
             fixed-mldsa65 (5), rotating-falcon512 (6), fixed-falcon512 (7), \
             rotating-falcon1024 (8), fixed-falcon1024 (9)"
        )),
    }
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

fn persist_key_file(
    dir: &Path,
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    authority_id: AuthorityIdHash,
    seed: &Zeroizing<[u8; 32]>,
) -> Result<PathBuf, String> {
    ensure_private_dir(dir)?;
    let role_str = match role {
        ConsensusRole::Aura => "aura",
        ConsensusRole::Grandpa => "grandpa",
    };
    let id_hex = hex::encode(authority_id);
    let file_path = dir.join(format!("{role_str}-{}-{id_hex}.json", profile.as_u8()));
    let envelope = PersistedKeyFile {
        version: subtensor_pq_consensus::CONSENSUS_KEY_VERSION,
        role,
        profile,
        authority_id: format!("0x{id_hex}"),
        seed_hex: format!("0x{}", hex::encode(**seed)),
    };
    let serialized = Zeroizing::new(
        serde_json::to_string_pretty(&envelope)
            .map_err(|e| format!("failed to serialize pq-keystore file: {e}"))?,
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
            "failed to create pq-keystore file {}: {e}",
            file_path.display()
        )
    })?;
    file.write_all(serialized.as_bytes()).map_err(|e| {
        format!(
            "failed to write pq-keystore file {}: {e}",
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
///
/// All methods check `sc_rpc_api::DenyUnsafe` from request extensions (failing closed when
/// absent) so remote/public RPC endpoints cannot generate keys, enumerate local validator keys,
/// or trigger unbounded PQ verification work.
pub fn rpc_methods(keystore: Arc<PqKeystore>) -> Result<jsonrpsee::Methods, sc_service::Error> {
    let mut module = RpcModule::new(keystore);

    module
        .register_method("pqConsensus_rotateKeys", |params, ks, ext| {
            ensure_rpc_safe(ext)?;
            let (aura_arg, grandpa_arg): (serde_json::Value, serde_json::Value) =
                params.parse().map_err(|e| {
                    ErrorObjectOwned::owned(
                        -32602,
                        format!("expected [auraProfile, grandpaProfile]: {e}"),
                        None::<()>,
                    )
                })?;
            let aura_profile = parse_json_profile(&aura_arg).map_err(invalid_params_err)?;
            let grandpa_profile = parse_json_profile(&grandpa_arg).map_err(invalid_params_err)?;

            let (aura, _aura_phrase) = ks
                .generate_and_insert(ConsensusRole::Aura, aura_profile)
                .map_err(internal_rpc_err)?;
            let (grandpa, _grandpa_phrase) = ks
                .generate_and_insert(ConsensusRole::Grandpa, grandpa_profile)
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
/// `Ed25519`, `Ecdsa`) AND all 8 PQ/rotating consensus profiles through identical commands.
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
            let KeystoreConfig::Path { path, password } =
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
            let pass_str = password
                .as_ref()
                .map(|p| p.expose_secret().as_str())
                .unwrap_or("");
            let id = ks
                .insert_from_secret(role, pq_profile, &suri, pass_str)
                .map_err(sc_cli::Error::Input)?;
            println!(
                "Inserted {:?} ({:?}, profile={}) key into {}:\n  authorityId: 0x{}\n  ss58Address: {}",
                role,
                pq_profile,
                pq_profile.as_u8(),
                pq_dir.display(),
                hex::encode(id),
                format_ss58_authority_id(&id),
            );
            Ok(())
        }
    }
}

fn run_unified_generate(cmd: &UnifiedGenerateKeyCmd) -> sc_cli::Result<()> {
    let words = match cmd.words {
        Some(w) if [12, 15, 18, 21, 24].contains(&w) => w,
        Some(_) => {
            return Err(sc_cli::Error::Input(
                "Invalid number of words given for phrase: must be 12/15/18/21/24".into(),
            ));
        }
        None => match cmd.scheme.into_classical_or_pq() {
            Ok(_) => 12,
            Err(_) => 24,
        },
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
            let pass_str = password
                .as_ref()
                .map(|p| p.expose_secret().as_str())
                .unwrap_or("");
            let ks = PqKeystore::new_in_memory();
            if let Some(key_type) = cmd.key_type.as_deref() {
                let role = parse_role_str(key_type).map_err(sc_cli::Error::Input)?;
                let (public, mnemonic) = ks
                    .generate_and_insert_with_words(role, pq_profile, words, pass_str)
                    .map_err(sc_cli::Error::Input)?;
                let output = serde_json::json!({
                    "mnemonic": &*mnemonic,
                    "role": public.role,
                    "profileId": public.profile_id,
                    "profile": public.profile,
                    "authorityId": public.authority_id,
                    "ss58Address": public.ss58_address,
                    "descriptor": public.descriptor,
                    "generation0PublicKey": public.generation_0_public_key,
                    "proofOfPossession": public.proof_of_possession,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&output)
                        .map_err(|e| sc_cli::Error::Input(e.to_string()))?
                );
            } else {
                let (aura, mnemonic) = ks
                    .generate_and_insert_with_words(
                        ConsensusRole::Aura,
                        pq_profile,
                        words,
                        pass_str,
                    )
                    .map_err(sc_cli::Error::Input)?;
                let gp_id = ks
                    .insert_from_secret(ConsensusRole::Grandpa, pq_profile, &mnemonic, pass_str)
                    .map_err(sc_cli::Error::Input)?;
                let grandpa = ks
                    .export_generation_0_public(ConsensusRole::Grandpa, gp_id)
                    .map_err(sc_cli::Error::Input)?;
                let output = serde_json::json!({
                    "mnemonic": &*mnemonic,
                    "profileId": pq_profile.as_u8(),
                    "profile": pq_profile,
                    "aura": aura,
                    "grandpa": grandpa,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&output)
                        .map_err(|e| sc_cli::Error::Input(e.to_string()))?
                );
            }
            Ok(())
        }
    }
}

fn inspect_pq_role(
    seed: &[u8; 32],
    role: ConsensusRole,
    profile: ConsensusKeyProfile,
    generation: u64,
) -> Result<serde_json::Value, sc_cli::Error> {
    let (base_index, descriptor, _) = resolve_off_curve_identity(seed, role, profile)
        .map_err(|e| sc_cli::Error::Input(e.into()))?;
    let authority_id = descriptor.authority_id();
    let pk = derive_public_key_with_base(seed, role, profile, base_index, generation)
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
        "authorityId": format!("0x{}", hex::encode(authority_id)),
        "ss58Address": format_ss58_authority_id(&authority_id),
        "descriptor": descriptor,
        "publicKey": format!("0x{}", hex::encode(pk.as_slice())),
        "proofOfPossession": pop,
    }))
}

fn run_unified_inspect(cmd: &UnifiedInspectKeyCmd) -> sc_cli::Result<()> {
    let uri = cli_utils::read_uri(cmd.uri.as_ref())?;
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
                let raw = decode_hex_32(&uri).map_err(sc_cli::Error::Input)?;
                let output = serde_json::json!({
                    "authorityId": format!("0x{}", hex::encode(*raw)),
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
            let pass_str = password
                .as_ref()
                .map(|p| p.expose_secret().as_str())
                .unwrap_or("");
            let seed = secret_to_master_seed(&uri, pass_str).map_err(sc_cli::Error::Input)?;
            let output = if let Some(key_type) = cmd.key_type.as_deref() {
                let role = parse_role_str(key_type).map_err(sc_cli::Error::Input)?;
                inspect_pq_role(&seed, role, pq_profile, cmd.generation)?
            } else {
                let aura = inspect_pq_role(&seed, ConsensusRole::Aura, pq_profile, cmd.generation)?;
                let grandpa =
                    inspect_pq_role(&seed, ConsensusRole::Grandpa, pq_profile, cmd.generation)?;
                serde_json::json!({
                    "profileId": pq_profile.as_u8(),
                    "profile": pq_profile,
                    "generation": cmd.generation,
                    "aura": aura,
                    "grandpa": grandpa,
                })
            };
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
    /// of the 8 PQ/rotating [`ConsensusKeyProfile`] variants.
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
    use sp_core::Pair as _;
    use sp_keystore::testing::MemoryKeystore;
    use subtensor_pq_consensus::{
        AuraAuthorityEntry, AuthorityRecord, ConsensusKeyRegistration, key_commitment,
        signing::{derive_descriptor, derive_grandpa_registration, sign_grandpa_vote},
        verify_aura_seal_entry, verify_grandpa_vote_entry, verify_pop,
    };

    #[test]
    fn disk_keystore_persists_with_0600_and_signs_all_eight_profiles() {
        let mut nonce_bytes = [0u8; 8];
        OsRng.fill_bytes(&mut nonce_bytes);
        let dir =
            std::env::temp_dir().join(format!("subtensor-pq-ks-test-{}", hex::encode(nonce_bytes)));

        {
            let ks = PqKeystore::open(dir.clone()).unwrap();
            for (idx, profile) in PQ_AND_ROTATING_PROFILES.iter().copied().enumerate() {
                let (pub_aura, mnemonic) = ks
                    .generate_and_insert(ConsensusRole::Aura, profile)
                    .unwrap();
                assert!(verify_pop(&pub_aura.proof_of_possession));

                // Also insert GRANDPA key from the same 24-word mnemonic (role-domain separated!).
                let gp_id = ks
                    .insert_from_secret(ConsensusRole::Grandpa, profile, &mnemonic, "")
                    .unwrap();
                let aura_id_bytes = decode_hex_32(&pub_aura.authority_id).unwrap();
                assert_ne!(*aura_id_bytes, gp_id);
                assert!(rejects_legacy_public_keys(&aura_id_bytes));
                assert!(rejects_legacy_public_keys(&gp_id));
                assert!(ks.has_key(ConsensusRole::Aura, &aura_id_bytes));
                assert!(ks.has_key(ConsensusRole::Grandpa, &gp_id));

                // Verify Aura seal (both registered and stateless fixed PQ) + GRANDPA vote round-trip.
                let pre = ks
                    .build_aura_pre_digest(&aura_id_bytes, 0, (idx as u64) + 1)
                    .unwrap();
                let pre_hash = [idx as u8; 32];
                if profile.is_fixed_quantum() {
                    let stateless_seal = ks
                        .sign_aura_seal(&aura_id_bytes, 0, &pre_hash, pre.slot, true)
                        .unwrap();
                    assert!(verify_aura_seal_entry(
                        &AuraAuthorityEntry::StatelessFixedPq {
                            authority_id: *aura_id_bytes,
                        },
                        &pre_hash,
                        pre.slot,
                        &stateless_seal
                    ));
                }
                let seal = ks
                    .sign_aura_seal(&aura_id_bytes, 0, &pre_hash, pre.slot, false)
                    .unwrap();
                let aura_rec = AuthorityRecord {
                    authority_id: *aura_id_bytes,
                    descriptor: pub_aura.descriptor,
                    generation: 0,
                    current_commitment: pub_aura.descriptor.initial_commitment,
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

                let gp_pop = ks.sign_pop(ConsensusRole::Grandpa, &gp_id, 0).unwrap();
                assert!(verify_pop(&gp_pop));
                let gp_desc = derive_descriptor(
                    &secret_to_master_seed(&mnemonic, "").unwrap(),
                    ConsensusRole::Grandpa,
                    profile,
                )
                .unwrap();
                let gp_rec = AuthorityRecord {
                    authority_id: gp_id,
                    descriptor: gp_desc,
                    generation: 0,
                    current_commitment: key_commitment(
                        ConsensusRole::Grandpa,
                        profile,
                        gp_pop.public_key.as_slice(),
                    )
                    .unwrap(),
                    active_public_key: Some(gp_pop.public_key),
                    next_commitment: gp_pop.next_commitment,
                };
                let vote = PqGrandpaVote {
                    kind: subtensor_pq_consensus::PqGrandpaVoteKind::Precommit,
                    target_hash: [0x55u8; 32],
                    target_number: 42u32,
                };
                let signed = ks.sign_grandpa_vote(&gp_id, 0, vote, 7, 1, false).unwrap();
                assert!(verify_grandpa_vote_entry(
                    &GrandpaAuthorityEntry::Registered(gp_rec),
                    7,
                    1,
                    &signed
                ));
                if profile.is_fixed_quantum() {
                    let stateless_signed =
                        ks.sign_grandpa_vote(&gp_id, 0, vote, 7, 1, true).unwrap();
                    assert!(verify_grandpa_vote_entry(
                        &GrandpaAuthorityEntry::StatelessFixedPq {
                            authority_id: gp_id,
                        },
                        7,
                        1,
                        &stateless_signed
                    ));
                }
            }
        }

        // Re-open from disk and confirm all 16 keys (8 Aura + 8 GRANDPA) reloaded cleanly
        // and every file has 0600 permissions on Unix.
        let reloaded = PqKeystore::open(dir.clone()).unwrap();
        assert_eq!(reloaded.list_keys().len(), 16);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for entry in fs::read_dir(&dir).unwrap() {
                let mode = entry.unwrap().metadata().unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unified_rpc_keystore_routes_classical_and_pq_keys_live() {
        let classical: KeystorePtr = Arc::new(MemoryKeystore::new());
        let pq = Arc::new(PqKeystore::new_in_memory());
        let unified = UnifiedRpcKeystore::wrap(classical.clone(), pq.clone());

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

        // 2. Live author_insertKey for PQ/rotating Aura (FixedMlDsa65) and GRANDPA (RotatingFalcon1024)
        //    routes automatically to PqKeystore by off-curve authority_id match!
        let seed_bob = dev_master_seed("//Bob");
        let pq_aura_id = derive_descriptor(
            &seed_bob,
            ConsensusRole::Aura,
            ConsensusKeyProfile::FixedMlDsa65,
        )
        .unwrap()
        .authority_id();
        let pq_gp_id = derive_descriptor(
            &seed_bob,
            ConsensusRole::Grandpa,
            ConsensusKeyProfile::RotatingFalcon1024,
        )
        .unwrap()
        .authority_id();

        unified
            .insert(sp_runtime::key_types::AURA, "//Bob", &pq_aura_id)
            .unwrap();
        unified
            .insert(sp_runtime::key_types::GRANDPA, "//Bob", &pq_gp_id)
            .unwrap();

        assert!(pq.has_key(ConsensusRole::Aura, &pq_aura_id));
        assert!(pq.has_key(ConsensusRole::Grandpa, &pq_gp_id));
        // Mixed classical Aura + PQ GRANDPA session check succeeds!
        assert!(unified.has_keys(&[
            (sr_pair.public().0.to_vec(), sp_runtime::key_types::AURA),
            (pq_gp_id.to_vec(), sp_runtime::key_types::GRANDPA),
        ]));
        // Pure PQ session check succeeds!
        assert!(unified.has_keys(&[
            (pq_aura_id.to_vec(), sp_runtime::key_types::AURA),
            (pq_gp_id.to_vec(), sp_runtime::key_types::GRANDPA),
        ]));
        // Mismatched secret for an off-curve ID is rejected!
        assert!(
            unified
                .insert(sp_runtime::key_types::AURA, "//Charlie", &pq_aura_id)
                .is_err()
        );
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

        // 1. Missing DenyUnsafe extension fails closed on every pqConsensus_* method with zero writes.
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

        // 2. DenyUnsafe::Yes (external RPC) rejects every pqConsensus_* method with zero writes.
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

        // 3. DenyUnsafe::No (local/unsafe RPC) succeeds for rotateKeys, listKeys, hasKey, and verifyWarpSyncProof.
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
        assert_eq!(ks.list_keys().len(), 2);

        let list_resp = invoke_sync("pqConsensus_listKeys", None, allow_ext.clone());
        assert!(list_resp.is_success());

        let has_params = format!(r#"["aura","{}"]"#, rotated.aura.authority_id);
        let has_resp = invoke_sync("pqConsensus_hasKey", Some(&has_params), allow_ext.clone());
        assert!(has_resp.is_success());
        let has_json: serde_json::Value = serde_json::from_str(has_resp.as_result()).unwrap();
        assert_eq!(has_json.get("result"), Some(&serde_json::Value::Bool(true)));

        // Verify a real SCALE-encoded single-fragment PQ warp-sync proof via RPC.
        let seed = [77u8; 32];
        let reg = derive_grandpa_registration(&seed, ConsensusKeyProfile::FixedMlDsa65).unwrap();
        let ConsensusKeyRegistration::Grandpa {
            descriptor,
            active_public_key,
            next_commitment,
        } = reg
        else {
            unreachable!();
        };
        let rec = AuthorityRecord {
            authority_id: descriptor.authority_id(),
            descriptor,
            generation: 0,
            current_commitment: descriptor.initial_commitment,
            active_public_key: Some(active_public_key),
            next_commitment,
        };
        let auths = vec![(GrandpaAuthorityEntry::Registered(rec), 1u64)];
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
            false,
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

        // Classical Sr25519 insert parses identically to upstream `sc-cli`.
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

        // Fixed ML-DSA-65 and Rotating Falcon-1024 insert use the exact same `key insert` syntax!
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

        // Generate & inspect accept both classical and PQ/rotating schemes.
        let cli_gen = Cli::try_parse_from([
            "node-subtensor",
            "key",
            "generate",
            "--scheme",
            "mldsa65",
            "--key-type",
            "aura",
        ])
        .unwrap();
        assert!(matches!(
            cli_gen.subcommand,
            Some(Subcommand::Key(UnifiedKeySubcommand::Generate(cmd)))
                if cmd.scheme == UnifiedScheme::FixedMlDsa65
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
}
