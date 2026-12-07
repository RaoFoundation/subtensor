//! Unified 11-key-type consensus keystore wrapper around Substrate's [`sp_keystore::Keystore`].
//!
//! Supports all 11 Bittensor wallet/key types for both Aura and GRANDPA:
//! - Classical (3): `Sr25519`, `Ed25519`, `Ecdsa` (delegated to `inner` `LocalKeystore` after
//!   enforcing live safety checks).
//! - Fixed PQ (3): `FixedMlDsa65` (5), `FixedFalcon512` (7), `FixedFalcon1024` (9).
//! - Rotating (5): `RotatingSr25519` (1), `RotatingEd25519` (3), `RotatingMlDsa65` (4),
//!   `RotatingFalcon512` (6), `RotatingFalcon1024` (8).
//!
//! Persists PQ and rotating session-key seeds under `<keystore>/pq/` using short Blake2-256
//! filenames (`<hex(key_type)><hex(blake2_256(profile_tag || pk))>`, 72 ASCII bytes, `0o600`)
//! so large PQ public keys never trigger `ENAMETOOLONG` on POSIX filesystems.

use bip39::Mnemonic;
use serde::{Deserialize, Serialize};
use sp_core::{
    Pair as _,
    crypto::{CryptoTypeId, KeyTypeId},
    ecdsa, ed25519, sr25519,
};
use sp_keystore::{Error as KeystoreError, Keystore, KeystorePtr};
use sp_runtime::codec::{self, Decode as _};
use std::{
    collections::HashMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};
use subtensor_pq_consensus::{
    ConsensusKeyProfile, RotatingAuthorityId, aura, falcon, grandpa, mldsa65,
    rotating::{self, ROTATING_ED25519_CRYPTO_ID, ROTATING_SR25519_CRYPTO_ID, wallet},
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const LOG_TARGET: &str = "pq-keystore";
const PERSISTED_KEY_VERSION: u8 = 1;

/// Authority metadata passed to [`AuthoritySafetyChecker`] before any key insertion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthoritySafetyTarget {
    /// Permanent 32-byte `AccountId32` corresponding to the inserted key.
    pub account_id: [u8; 32],
    /// Known profile (`None` only for unprefixed raw 32-byte classical keys where Sr25519 vs
    /// Ed25519 is not disambiguated by the caller).
    pub profile: Option<ConsensusKeyProfile>,
    /// True for classical non-rotating keys (`Sr25519`, `Ed25519`, `Ecdsa`).
    pub is_classical: bool,
    /// Active key generation when inserting a rotating authority ID.
    pub generation: Option<u64>,
    /// 64-byte key commitment (v1 commitments zero-padded in trailing 32 bytes) for PQ/rotating keys.
    pub commitment: Option<[u8; 64]>,
}

/// Live chain-state safety checker enforced on **every** key insertion (all 11 key types,
/// including all 3 classical types).
pub type AuthoritySafetyChecker =
    Arc<dyn Fn(&AuthoritySafetyTarget) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
struct StoredPqKey {
    #[zeroize(skip)]
    profile: ConsensusKeyProfile,
    seed: [u8; 32],
    #[zeroize(skip)]
    public_key: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct PersistedPqKeyFile {
    version: u8,
    profile: u8,
    seed_hex: String,
}

impl Drop for PersistedPqKeyFile {
    fn drop(&mut self) {
        self.seed_hex.zeroize();
    }
}

/// Keystore wrapper handling all 11 Bittensor consensus key types on top of [`KeystorePtr`].
pub struct PqKeystore {
    inner: KeystorePtr,
    pq_dir: Option<PathBuf>,
    pq_keys: RwLock<HashMap<(KeyTypeId, [u8; 32]), StoredPqKey>>,
    safety_check: Option<AuthoritySafetyChecker>,
}

impl PqKeystore {
    /// Wrap an inner keystore with optional on-disk PQ/rotating persistence under `keystore_path/pq`.
    #[cfg(test)]
    pub fn new(inner: KeystorePtr, keystore_path: Option<&Path>) -> Result<Arc<Self>, String> {
        Self::new_with_safety_check(inner, keystore_path, None)
    }

    /// Wrap an inner keystore with optional on-disk persistence and a live [`AuthoritySafetyChecker`].
    pub fn new_with_safety_check(
        inner: KeystorePtr,
        keystore_path: Option<&Path>,
        safety_check: Option<AuthoritySafetyChecker>,
    ) -> Result<Arc<Self>, String> {
        let pq_dir = keystore_path.map(|p| p.join("pq"));
        let mut loaded = HashMap::new();

        if let Some(ref dir) = pq_dir
            && dir.exists()
        {
            load_pq_dir(dir, &mut loaded)?;
        }
        // Backward compatibility: also load legacy `<keystore>/mldsa/` files if present.
        if let Some(legacy_dir) = keystore_path.map(|p| p.join("mldsa"))
            && legacy_dir.exists()
        {
            load_legacy_mldsa_dir(&legacy_dir, &mut loaded)?;
        }

        Ok(Arc::new(Self {
            inner,
            pq_dir,
            pq_keys: RwLock::new(loaded),
            safety_check,
        }))
    }

    fn enforce_safety(&self, target: &AuthoritySafetyTarget) -> Result<(), ()> {
        if let Some(ref checker) = self.safety_check
            && let Err(reason) = checker(target)
        {
            log::warn!(
                target: LOG_TARGET,
                "Rejected keystore insertion for account 0x{} (profile={:?}): {reason}",
                hex::encode(&target.account_id[..8]),
                target.profile,
            );
            return Err(());
        }
        Ok(())
    }

    fn store_pq_key(
        &self,
        key_type: KeyTypeId,
        profile: ConsensusKeyProfile,
        seed: [u8; 32],
        public_key: Vec<u8>,
    ) -> Result<(), String> {
        let fp = key_fingerprint(profile, &public_key);
        if let Some(ref dir) = self.pq_dir {
            persist_pq_seed(dir, key_type, &fp, profile, &seed)?;
        }
        let mut guard = self
            .pq_keys
            .write()
            .map_err(|_| "PQ keystore lock poisoned".to_string())?;
        guard.insert(
            (key_type, fp),
            StoredPqKey {
                profile,
                seed,
                public_key,
            },
        );
        Ok(())
    }

    fn has_pq_key(
        &self,
        key_type: KeyTypeId,
        profile: ConsensusKeyProfile,
        pk_bytes: &[u8],
    ) -> bool {
        if pk_bytes.len() != profile.public_key_len() {
            return false;
        }
        let fp = key_fingerprint(profile, pk_bytes);
        let Ok(guard) = self.pq_keys.read() else {
            return false;
        };
        guard.get(&(key_type, fp)).is_some_and(|entry| {
            entry.profile == profile && entry.public_key.as_slice() == pk_bytes
        })
    }

    fn has_any_pq_key_matching_pk(&self, key_type: KeyTypeId, pk_bytes: &[u8]) -> bool {
        let Ok(guard) = self.pq_keys.read() else {
            return false;
        };
        guard
            .iter()
            .any(|((kt, _), entry)| *kt == key_type && entry.public_key.as_slice() == pk_bytes)
    }

    fn sign_pq(
        &self,
        key_type: KeyTypeId,
        profile: ConsensusKeyProfile,
        pk_bytes: &[u8],
        msg: &[u8],
    ) -> Result<Option<Vec<u8>>, KeystoreError> {
        if pk_bytes.len() != profile.public_key_len() {
            return Err(KeystoreError::ValidationError(
                "Invalid PQ/rotating public key length".into(),
            ));
        }
        let fp = key_fingerprint(profile, pk_bytes);
        let entry = {
            let guard = self
                .pq_keys
                .read()
                .map_err(|_| KeystoreError::Other("PQ keystore lock poisoned".into()))?;
            guard
                .get(&(key_type, fp))
                .filter(|e| e.profile == profile && e.public_key.as_slice() == pk_bytes)
                .cloned()
        };
        let Some(entry) = entry else {
            return Ok(None);
        };
        let sig = wallet::sign_consensus_with_key_seed(entry.profile, &entry.seed, msg)
            .map_err(|e| KeystoreError::Other(e.into()))?;
        Ok(Some(sig))
    }

    fn insert_pq_resolved(
        &self,
        key_type: KeyTypeId,
        profile: ConsensusKeyProfile,
        account_id: [u8; 32],
        generation: Option<u64>,
        expected_pk: &[u8],
        suri_body: &str,
    ) -> Result<(), ()> {
        let comm = rotating::key_commitment(profile, expected_pk).map_err(|_| ())?;
        let seed =
            resolve_matching_pq_seed(profile, &account_id, generation, expected_pk, suri_body)?;
        self.enforce_safety(&AuthoritySafetyTarget {
            account_id,
            profile: Some(profile),
            is_classical: false,
            generation,
            commitment: Some(comm),
        })?;
        self.store_pq_key(key_type, profile, *seed, expected_pk.to_vec())
            .map_err(|_| ())
    }

    fn insert_classical_checked(
        &self,
        key_type: KeyTypeId,
        profile: Option<ConsensusKeyProfile>,
        account_id: [u8; 32],
        suri_body: &str,
        raw_pk: &[u8],
    ) -> Result<(), ()> {
        self.enforce_safety(&AuthoritySafetyTarget {
            account_id,
            profile,
            is_classical: true,
            generation: None,
            commitment: None,
        })?;
        self.inner.insert(key_type, suri_body, raw_pk)
    }
}

fn key_fingerprint(profile: ConsensusKeyProfile, pk_bytes: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(1usize.saturating_add(pk_bytes.len()));
    buf.push(profile.as_u8());
    buf.extend_from_slice(pk_bytes);
    sp_core::hashing::blake2_256(&buf)
}

fn pq_filename(key_type: KeyTypeId, fingerprint: &[u8; 32]) -> String {
    format!("{}{}", hex::encode(key_type.0), hex::encode(fingerprint))
}

fn parse_pq_filename(name: &str) -> Option<(KeyTypeId, [u8; 32])> {
    if name.len() != 72 {
        return None;
    }
    let key_type_hex = name.get(..8)?;
    let fp_hex = name.get(8..72)?;
    let key_type_bytes: [u8; 4] = hex::decode(key_type_hex).ok()?.try_into().ok()?;
    let fp_bytes: [u8; 32] = hex::decode(fp_hex).ok()?.try_into().ok()?;
    Some((KeyTypeId(key_type_bytes), fp_bytes))
}

fn load_pq_dir(
    dir: &Path,
    out: &mut HashMap<(KeyTypeId, [u8; 32]), StoredPqKey>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read PQ keystore dir {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read PQ keystore entry: {e}"))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((key_type, expected_fp)) = parse_pq_filename(name) else {
            log::warn!(
                target: LOG_TARGET,
                "Skipping unrecognized file in PQ keystore directory: {name}"
            );
            continue;
        };
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read PQ key file {}: {e}", path.display()))?;
        let file: PersistedPqKeyFile = serde_json::from_str(raw.trim())
            .map_err(|e| format!("invalid JSON in PQ key file {}: {e}", path.display()))?;
        if file.version != PERSISTED_KEY_VERSION {
            return Err(format!(
                "unsupported PQ key file version {} in {}",
                file.version,
                path.display()
            ));
        }
        let profile = ConsensusKeyProfile::from_u8(file.profile)
            .filter(|p| !p.is_classical())
            .ok_or_else(|| format!("invalid PQ profile {} in {}", file.profile, path.display()))?;
        let hex_body = file
            .seed_hex
            .strip_prefix("0x")
            .or_else(|| file.seed_hex.strip_prefix("0X"))
            .unwrap_or(&file.seed_hex);
        let seed_bytes = hex::decode(hex_body)
            .map_err(|e| format!("invalid hex seed in {}: {e}", path.display()))?;
        let seed: [u8; 32] = seed_bytes
            .try_into()
            .map_err(|_| format!("PQ seed must be 32 bytes in {}", path.display()))?;
        let public_key = wallet::derive_public_key_from_seed(profile, &seed)
            .map_err(|e| format!("failed deriving PQ public key in {}: {e}", path.display()))?;
        let actual_fp = key_fingerprint(profile, &public_key);
        if actual_fp != expected_fp {
            return Err(format!(
                "PQ key file {} fingerprint mismatch (corrupted or renamed key file)",
                path.display()
            ));
        }
        out.insert(
            (key_type, actual_fp),
            StoredPqKey {
                profile,
                seed,
                public_key,
            },
        );
    }
    Ok(())
}

fn load_legacy_mldsa_dir(
    dir: &Path,
    out: &mut HashMap<(KeyTypeId, [u8; 32]), StoredPqKey>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read legacy mldsa dir {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read legacy mldsa entry: {e}"))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((key_type, _legacy_fp)) = parse_pq_filename(name) else {
            continue;
        };
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read legacy mldsa key {}: {e}", path.display()))?;
        let suri: String = serde_json::from_str(raw.trim())
            .map_err(|e| format!("invalid JSON in legacy mldsa key {}: {e}", path.display()))?;
        let pair = mldsa65::Pair::from_suri(&suri)
            .map_err(|e| format!("invalid legacy mldsa seed in {}: {e}", path.display()))?;
        let pk = pair.public().as_slice().to_vec();
        let fp = key_fingerprint(ConsensusKeyProfile::FixedMlDsa65, &pk);
        out.entry((key_type, fp)).or_insert(StoredPqKey {
            profile: ConsensusKeyProfile::FixedMlDsa65,
            seed: *pair.seed(),
            public_key: pk,
        });
    }
    Ok(())
}

fn persist_pq_seed(
    dir: &Path,
    key_type: KeyTypeId,
    fingerprint: &[u8; 32],
    profile: ConsensusKeyProfile,
    seed: &[u8; 32],
) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create PQ keystore dir {}: {e}", dir.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let final_path = dir.join(pq_filename(key_type, fingerprint));
    let tmp_path = dir.join(format!(".{}.tmp", pq_filename(key_type, fingerprint)));
    let file_obj = PersistedPqKeyFile {
        version: PERSISTED_KEY_VERSION,
        profile: profile.as_u8(),
        seed_hex: format!("0x{}", hex::encode(seed)),
    };
    let content = Zeroizing::new(
        serde_json::to_string(&file_obj)
            .map_err(|e| format!("failed to serialize PQ seed: {e}"))?,
    );

    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600);
    }

    let mut file = open_opts
        .open(&tmp_path)
        .map_err(|e| format!("failed to open temp PQ key file: {e}"))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("failed to write temp PQ key file: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("failed to sync temp PQ key file: {e}"))?;
    drop(file);

    fs::rename(&tmp_path, &final_path)
        .map_err(|e| format!("failed to commit PQ key file {}: {e}", final_path.display()))?;
    Ok(())
}

/// Split an optional `<profile>:` prefix (e.g. `falcon512://Alice` or `rotating-sr25519:0x...`)
/// from the underlying SURI/seed/mnemonic body.
fn split_profile_prefix(suri: &str) -> (Option<ConsensusKeyProfile>, &str) {
    let trimmed = suri.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && !prefix.contains(' ')
        && !prefix.contains('/')
        && let Some(profile) = ConsensusKeyProfile::from_name(prefix)
    {
        return (Some(profile), rest.trim());
    }
    (None, trimmed)
}

/// Derive a 32-byte wallet `master_seed` from hex, BIP39 mnemonic (matching `bittensor-core`),
/// or dev SURI (`//Alice`, `//Alice//aura`, ...).
fn parse_wallet_master_seed(
    profile: ConsensusKeyProfile,
    suri_body: &str,
) -> Option<Zeroizing<[u8; 32]>> {
    let trimmed = suri_body.trim();
    if let Some(hex_body) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        && !hex_body.contains('/')
        && let Ok(bytes) = hex::decode(hex_body)
        && let Ok(arr) = <[u8; 32]>::try_from(bytes)
    {
        return Some(Zeroizing::new(arr));
    }

    // Try BIP39 mnemonic matching `sdk/bittensor-core::Keypair::from_mnemonic`.
    if !trimmed.starts_with('/') && trimmed.contains(' ') {
        let (phrase_part, password) = match trimmed.split_once("///") {
            Some((p, pw)) => (p.trim(), Some(pw)),
            None => (trimmed, None),
        };
        if profile.is_hashed_v1() {
            if let Ok((_pair, seed)) = sr25519::Pair::from_phrase(phrase_part, password) {
                return Some(Zeroizing::new(seed));
            }
        } else if let Ok(mnemonic) = Mnemonic::parse_in(bip39::Language::English, phrase_part)
            && mnemonic.word_count() == 24
        {
            let expanded = Zeroizing::new(mnemonic.to_seed(password.unwrap_or("")));
            if let Some(prefix) = expanded.get(..32)
                && let Ok(arr) = <[u8; 32]>::try_from(prefix)
            {
                return Some(Zeroizing::new(arr));
            }
        }
    }

    None
}

/// Resolve the exact concrete 32-byte signing key seed matching `(profile, account_id, generation,
/// expected_pk)` from either:
/// 1. A direct key SURI (`mldsa65::Pair::from_suri` / `falcon::Pair*::from_suri` / raw 32B seed), or
/// 2. A Bittensor wallet `master_seed` (hex or BIP39 mnemonic) via `wallet::derive_wallet_seed`.
fn resolve_matching_pq_seed(
    profile: ConsensusKeyProfile,
    expected_account: &[u8; 32],
    generation: Option<u64>,
    expected_pk: &[u8],
    suri_body: &str,
) -> Result<Zeroizing<[u8; 32]>, ()> {
    if expected_pk.len() != profile.public_key_len() {
        return Err(());
    }

    // 1. Direct SURI derivation for fixed PQ profiles (e.g. `//Alice//aura` or direct key seed).
    match profile {
        ConsensusKeyProfile::FixedMlDsa65 => {
            if let Ok(pair) = mldsa65::Pair::from_suri(suri_body)
                && pair.public().as_slice() == expected_pk
            {
                return Ok(Zeroizing::new(*pair.seed()));
            }
        }
        ConsensusKeyProfile::FixedFalcon512 => {
            if let Ok(pair) = falcon::Pair512::from_suri(suri_body)
                && pair.public().as_slice() == expected_pk
            {
                return Ok(Zeroizing::new(*pair.seed()));
            }
        }
        ConsensusKeyProfile::FixedFalcon1024 => {
            if let Ok(pair) = falcon::Pair1024::from_suri(suri_body)
                && pair.public().as_slice() == expected_pk
            {
                return Ok(Zeroizing::new(*pair.seed()));
            }
        }
        _ => {}
    }

    // 2. Direct raw 32-byte key seed (for any of the 8 PQ/rotating profiles).
    if let Some(hex_body) = suri_body
        .strip_prefix("0x")
        .or_else(|| suri_body.strip_prefix("0X"))
        && !hex_body.contains('/')
        && let Ok(bytes) = hex::decode(hex_body)
        && let Ok(direct_seed) = <[u8; 32]>::try_from(bytes)
        && let Ok(pk) = wallet::derive_public_key_from_seed(profile, &direct_seed)
        && pk.as_slice() == expected_pk
    {
        return Ok(Zeroizing::new(direct_seed));
    }

    // 3. Bittensor wallet master_seed (hex or BIP39 mnemonic) via HKDF matching `bittensor-core`.
    let master_seed = parse_wallet_master_seed(profile, suri_body).ok_or(())?;
    if profile.is_fixed_quantum() {
        let (index, _desc, pk) =
            wallet::resolve_wallet_identity_matching_id(&master_seed, profile, expected_account)
                .map_err(|_| ())?;
        if pk.as_slice() != expected_pk {
            return Err(());
        }
        return wallet::derive_wallet_seed(&master_seed, profile, index).map_err(|_| ());
    }

    if profile.is_rotating() {
        let gen_idx = generation.unwrap_or(0);
        let gen_seed =
            wallet::derive_wallet_seed(&master_seed, profile, gen_idx).map_err(|_| ())?;
        let pk = wallet::derive_public_key_from_seed(profile, &gen_seed).map_err(|_| ())?;
        if pk.as_slice() != expected_pk {
            return Err(());
        }
        return Ok(gen_seed);
    }

    Err(())
}

fn profile_for_crypto_id(crypto_id: CryptoTypeId) -> Option<ConsensusKeyProfile> {
    if crypto_id == mldsa65::CRYPTO_ID {
        Some(ConsensusKeyProfile::FixedMlDsa65)
    } else if crypto_id == mldsa65::ROTATING_CRYPTO_ID {
        Some(ConsensusKeyProfile::RotatingMlDsa65)
    } else if crypto_id == falcon::CRYPTO_ID_512 {
        Some(ConsensusKeyProfile::FixedFalcon512)
    } else if crypto_id == falcon::ROTATING_CRYPTO_ID_512 {
        Some(ConsensusKeyProfile::RotatingFalcon512)
    } else if crypto_id == falcon::CRYPTO_ID_1024 {
        Some(ConsensusKeyProfile::FixedFalcon1024)
    } else if crypto_id == falcon::ROTATING_CRYPTO_ID_1024 {
        Some(ConsensusKeyProfile::RotatingFalcon1024)
    } else if crypto_id == ROTATING_SR25519_CRYPTO_ID {
        Some(ConsensusKeyProfile::RotatingSr25519)
    } else if crypto_id == ROTATING_ED25519_CRYPTO_ID {
        Some(ConsensusKeyProfile::RotatingEd25519)
    } else {
        None
    }
}

impl Keystore for PqKeystore {
    fn sr25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sr25519::Public> {
        self.inner.sr25519_public_keys(key_type)
    }

    fn sr25519_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sr25519::Public, KeystoreError> {
        self.inner.sr25519_generate_new(key_type, seed)
    }

    fn sr25519_sign(
        &self,
        key_type: KeyTypeId,
        public: &sr25519::Public,
        msg: &[u8],
    ) -> Result<Option<sr25519::Signature>, KeystoreError> {
        self.inner.sr25519_sign(key_type, public, msg)
    }

    fn sr25519_vrf_sign(
        &self,
        key_type: KeyTypeId,
        public: &sr25519::Public,
        data: &sr25519::vrf::VrfSignData,
    ) -> Result<Option<sr25519::vrf::VrfSignature>, KeystoreError> {
        self.inner.sr25519_vrf_sign(key_type, public, data)
    }

    fn sr25519_vrf_pre_output(
        &self,
        key_type: KeyTypeId,
        public: &sr25519::Public,
        input: &sr25519::vrf::VrfInput,
    ) -> Result<Option<sr25519::vrf::VrfPreOutput>, KeystoreError> {
        self.inner.sr25519_vrf_pre_output(key_type, public, input)
    }

    fn ed25519_public_keys(&self, key_type: KeyTypeId) -> Vec<ed25519::Public> {
        self.inner.ed25519_public_keys(key_type)
    }

    fn ed25519_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<ed25519::Public, KeystoreError> {
        self.inner.ed25519_generate_new(key_type, seed)
    }

    fn ed25519_sign(
        &self,
        key_type: KeyTypeId,
        public: &ed25519::Public,
        msg: &[u8],
    ) -> Result<Option<ed25519::Signature>, KeystoreError> {
        self.inner.ed25519_sign(key_type, public, msg)
    }

    fn ecdsa_public_keys(&self, key_type: KeyTypeId) -> Vec<ecdsa::Public> {
        self.inner.ecdsa_public_keys(key_type)
    }

    fn ecdsa_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<ecdsa::Public, KeystoreError> {
        self.inner.ecdsa_generate_new(key_type, seed)
    }

    fn ecdsa_sign(
        &self,
        key_type: KeyTypeId,
        public: &ecdsa::Public,
        msg: &[u8],
    ) -> Result<Option<ecdsa::Signature>, KeystoreError> {
        self.inner.ecdsa_sign(key_type, public, msg)
    }

    fn ecdsa_sign_prehashed(
        &self,
        key_type: KeyTypeId,
        public: &ecdsa::Public,
        msg: &[u8; 32],
    ) -> Result<Option<ecdsa::Signature>, KeystoreError> {
        self.inner.ecdsa_sign_prehashed(key_type, public, msg)
    }

    fn insert(&self, key_type: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), ()> {
        let (prefixed_profile, suri_body) = split_profile_prefix(suri);

        // 1. Fixed 1996-byte `aura::AuthorityId` ByteArray form (covers all 11 types!).
        // Fall through if `from_raw_bytes` does not match (e.g., SCALE-encoded `RotatingMlDsa65`
        // `grandpa::AuthorityId` also happens to be 1996 bytes).
        if key_type != sp_application_crypto::key_types::GRANDPA
            && public.len() == aura::RAW_PUBLIC_LEN
            && let Ok(aura_id) = aura::AuthorityId::from_raw_bytes(public)
        {
            return self.insert_aura_id(key_type, &aura_id, prefixed_profile, suri_body);
        }

        // 2. Raw PQ public keys (1952B ML-DSA-65, 897B Falcon-512, 1793B Falcon-1024).
        if public.len() == mldsa65::PUBLIC_KEY_LEN {
            let profile = prefixed_profile.unwrap_or(ConsensusKeyProfile::FixedMlDsa65);
            if !matches!(
                profile,
                ConsensusKeyProfile::FixedMlDsa65 | ConsensusKeyProfile::RotatingMlDsa65
            ) {
                return Err(());
            }
            let pk_arr: [u8; mldsa65::PUBLIC_KEY_LEN] = public.try_into().map_err(|_| ())?;
            let account_id = if profile == ConsensusKeyProfile::FixedMlDsa65 {
                mldsa65::Public::from_raw(pk_arr).to_id32()
            } else {
                RotatingAuthorityId::from_gen0_public_key(profile, public.to_vec())
                    .map_err(|_| ())?
                    .account
            };
            return self.insert_pq_resolved(
                key_type,
                profile,
                account_id,
                profile.is_rotating().then_some(0),
                public,
                suri_body,
            );
        }
        if public.len() == falcon::PUBLIC_KEY_LEN_512 {
            let profile = prefixed_profile.unwrap_or(ConsensusKeyProfile::FixedFalcon512);
            if !matches!(
                profile,
                ConsensusKeyProfile::FixedFalcon512 | ConsensusKeyProfile::RotatingFalcon512
            ) {
                return Err(());
            }
            let pk_arr: [u8; falcon::PUBLIC_KEY_LEN_512] = public.try_into().map_err(|_| ())?;
            let account_id = if profile == ConsensusKeyProfile::FixedFalcon512 {
                falcon::Public512::from_raw(pk_arr).to_id32()
            } else {
                RotatingAuthorityId::from_gen0_public_key(profile, public.to_vec())
                    .map_err(|_| ())?
                    .account
            };
            return self.insert_pq_resolved(
                key_type,
                profile,
                account_id,
                profile.is_rotating().then_some(0),
                public,
                suri_body,
            );
        }
        if public.len() == falcon::PUBLIC_KEY_LEN_1024 {
            let profile = prefixed_profile.unwrap_or(ConsensusKeyProfile::FixedFalcon1024);
            if !matches!(
                profile,
                ConsensusKeyProfile::FixedFalcon1024 | ConsensusKeyProfile::RotatingFalcon1024
            ) {
                return Err(());
            }
            let pk_arr: [u8; falcon::PUBLIC_KEY_LEN_1024] = public.try_into().map_err(|_| ())?;
            let account_id = if profile == ConsensusKeyProfile::FixedFalcon1024 {
                falcon::Public1024::from_raw(pk_arr).to_id32()
            } else {
                RotatingAuthorityId::from_gen0_public_key(profile, public.to_vec())
                    .map_err(|_| ())?
                    .account
            };
            return self.insert_pq_resolved(
                key_type,
                profile,
                account_id,
                profile.is_rotating().then_some(0),
                public,
                suri_body,
            );
        }

        // 3. Raw 33-byte compressed secp256k1 ECDSA public key (starts with 0x02 or 0x03).
        if public.len() == 33 && matches!(public.first().copied(), Some(0x02 | 0x03)) {
            if let Some(p) = prefixed_profile
                && p != ConsensusKeyProfile::ClassicalEcdsa
            {
                return Err(());
            }
            let account_id = sp_core::hashing::blake2_256(public);
            return self.insert_classical_checked(
                key_type,
                Some(ConsensusKeyProfile::ClassicalEcdsa),
                account_id,
                suri_body,
                public,
            );
        }

        // 4. Raw 32-byte key: either rotating-classical (when prefixed) or classical Sr25519/Ed25519.
        if public.len() == 32 {
            let pk32: [u8; 32] = public.try_into().map_err(|_| ())?;
            if let Some(profile) = prefixed_profile
                && profile.is_hashed_v1()
            {
                let rot = RotatingAuthorityId::from_gen0_public_key(profile, public.to_vec())
                    .map_err(|_| ())?;
                return self.insert_pq_resolved(
                    key_type,
                    profile,
                    rot.account,
                    Some(0),
                    public,
                    suri_body,
                );
            }
            if let Some(profile) = prefixed_profile
                && !matches!(
                    profile,
                    ConsensusKeyProfile::ClassicalSr25519 | ConsensusKeyProfile::ClassicalEd25519
                )
            {
                return Err(());
            }
            return self.insert_classical_checked(
                key_type,
                prefixed_profile,
                pk32,
                suri_body,
                public,
            );
        }

        // 5. SCALE-encoded `grandpa::AuthorityId` (for GRANDPA) or `aura::AuthorityId` (for Aura/other).
        if key_type == sp_application_crypto::key_types::GRANDPA {
            if let Ok(gran_id) = grandpa::AuthorityId::decode(&mut &public[..])
                && codec::Encode::encode(&gran_id) == public
            {
                return self.insert_grandpa_id(key_type, &gran_id, prefixed_profile, suri_body);
            }
        } else if let Ok(aura_id) = aura::AuthorityId::decode(&mut &public[..])
            && codec::Encode::encode(&aura_id) == public
        {
            return self.insert_aura_id(key_type, &aura_id, prefixed_profile, suri_body);
        }

        // Fallback: try decoding as SCALE `grandpa::AuthorityId` for non-GRANDPA or vice versa.
        if let Ok(gran_id) = grandpa::AuthorityId::decode(&mut &public[..])
            && codec::Encode::encode(&gran_id) == public
        {
            return self.insert_grandpa_id(key_type, &gran_id, prefixed_profile, suri_body);
        }

        Err(())
    }

    fn keys(&self, key_type: KeyTypeId) -> Result<Vec<Vec<u8>>, KeystoreError> {
        let mut keys = self.inner.keys(key_type)?;
        let guard = self
            .pq_keys
            .read()
            .map_err(|_| KeystoreError::Other("PQ keystore lock poisoned".into()))?;
        for ((kt, _), entry) in guard.iter() {
            if *kt == key_type {
                keys.push(entry.public_key.clone());
            }
        }
        Ok(keys)
    }

    fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
        public_keys.iter().all(|(pk, key_type)| {
            if pk.len() == aura::RAW_PUBLIC_LEN {
                let Ok(aura_id) = aura::AuthorityId::from_raw_bytes(pk) else {
                    return false;
                };
                if let Some(sr) = aura_id.as_sr25519() {
                    return self.inner.has_keys(&[(sr.0.to_vec(), *key_type)]);
                }
                if let Some(ed) = aura_id.as_ed25519() {
                    return self.inner.has_keys(&[(ed.0.to_vec(), *key_type)]);
                }
                if let Some(ec) = aura_id.as_ecdsa() {
                    return self.inner.has_keys(&[(ec.0.to_vec(), *key_type)]);
                }
                if let Some(pq) = aura_id.as_mldsa65() {
                    return self.has_pq_key(
                        *key_type,
                        ConsensusKeyProfile::FixedMlDsa65,
                        pq.as_slice(),
                    );
                }
                if let Some(f512) = aura_id.as_falcon512() {
                    return self.has_pq_key(
                        *key_type,
                        ConsensusKeyProfile::FixedFalcon512,
                        f512.as_slice(),
                    );
                }
                if let Some(f1024) = aura_id.as_falcon1024() {
                    return self.has_pq_key(
                        *key_type,
                        ConsensusKeyProfile::FixedFalcon1024,
                        f1024.as_slice(),
                    );
                }
                if let Some(rot) = aura_id.as_rotating()
                    && let Some(profile) = rot.consensus_profile()
                {
                    return self.has_pq_key(*key_type, profile, rot.public_key.as_slice());
                }
                return false;
            }
            if self.has_any_pq_key_matching_pk(*key_type, pk) {
                return true;
            }
            self.inner.has_keys(&[(pk.clone(), *key_type)])
        })
    }

    fn sign_with(
        &self,
        id: KeyTypeId,
        crypto_id: CryptoTypeId,
        public: &[u8],
        msg: &[u8],
    ) -> Result<Option<Vec<u8>>, KeystoreError> {
        if let Some(profile) = profile_for_crypto_id(crypto_id) {
            return self.sign_pq(id, profile, public, msg);
        }
        if crypto_id == aura::CRYPTO_ID {
            let aura_id = aura::AuthorityId::from_raw_bytes(public)
                .map_err(|e| KeystoreError::ValidationError(e.into()))?;
            if let Some(sr) = aura_id.as_sr25519() {
                return Ok(self.inner.sr25519_sign(id, &sr, msg)?.map(|s| s.0.to_vec()));
            }
            if let Some(ed) = aura_id.as_ed25519() {
                return Ok(self
                    .inner
                    .ed25519_sign(id, &ed, msg)?
                    .map(|s| codec::Encode::encode(&aura::AuthoritySignature::from_ed25519(s))));
            }
            if let Some(ec) = aura_id.as_ecdsa() {
                return Ok(self
                    .inner
                    .ecdsa_sign(id, &ec, msg)?
                    .map(|s| codec::Encode::encode(&aura::AuthoritySignature::from_ecdsa(s))));
            }
            if let Some(pq) = aura_id.as_mldsa65() {
                let Some(raw) =
                    self.sign_pq(id, ConsensusKeyProfile::FixedMlDsa65, pq.as_slice(), msg)?
                else {
                    return Ok(None);
                };
                let sig = aura::AuthoritySignature::from_profile_and_raw(
                    ConsensusKeyProfile::FixedMlDsa65,
                    &raw,
                )
                .map_err(|e| KeystoreError::Other(e.into()))?;
                return Ok(Some(codec::Encode::encode(&sig)));
            }
            if let Some(f512) = aura_id.as_falcon512() {
                let Some(raw) = self.sign_pq(
                    id,
                    ConsensusKeyProfile::FixedFalcon512,
                    f512.as_slice(),
                    msg,
                )?
                else {
                    return Ok(None);
                };
                let sig = aura::AuthoritySignature::from_profile_and_raw(
                    ConsensusKeyProfile::FixedFalcon512,
                    &raw,
                )
                .map_err(|e| KeystoreError::Other(e.into()))?;
                return Ok(Some(codec::Encode::encode(&sig)));
            }
            if let Some(f1024) = aura_id.as_falcon1024() {
                let Some(raw) = self.sign_pq(
                    id,
                    ConsensusKeyProfile::FixedFalcon1024,
                    f1024.as_slice(),
                    msg,
                )?
                else {
                    return Ok(None);
                };
                let sig = aura::AuthoritySignature::from_profile_and_raw(
                    ConsensusKeyProfile::FixedFalcon1024,
                    &raw,
                )
                .map_err(|e| KeystoreError::Other(e.into()))?;
                return Ok(Some(codec::Encode::encode(&sig)));
            }
            if let Some(rot) = aura_id.as_rotating()
                && let Some(profile) = rot.consensus_profile()
            {
                let Some(raw) = self.sign_pq(id, profile, rot.public_key.as_slice(), msg)? else {
                    return Ok(None);
                };
                let sig = aura::AuthoritySignature::from_profile_and_raw(profile, &raw)
                    .map_err(|e| KeystoreError::Other(e.into()))?;
                return Ok(Some(codec::Encode::encode(&sig)));
            }
            return Err(KeystoreError::ValidationError(
                "Invalid unified Aura public key".into(),
            ));
        }
        self.inner.sign_with(id, crypto_id, public, msg)
    }
}

impl PqKeystore {
    fn insert_aura_id(
        &self,
        key_type: KeyTypeId,
        aura_id: &aura::AuthorityId,
        prefixed_profile: Option<ConsensusKeyProfile>,
        suri_body: &str,
    ) -> Result<(), ()> {
        let profile = aura_id.profile().ok_or(())?;
        if let Some(p) = prefixed_profile
            && p != profile
        {
            return Err(());
        }
        if let Some(sr) = aura_id.as_sr25519() {
            return self.insert_classical_checked(key_type, Some(profile), sr.0, suri_body, &sr.0);
        }
        if let Some(ed) = aura_id.as_ed25519() {
            return self.insert_classical_checked(key_type, Some(profile), ed.0, suri_body, &ed.0);
        }
        if let Some(ec) = aura_id.as_ecdsa() {
            return self.insert_classical_checked(
                key_type,
                Some(profile),
                aura_id.to_id32(),
                suri_body,
                &ec.0,
            );
        }
        if let Some(pq) = aura_id.as_mldsa65() {
            return self.insert_pq_resolved(
                key_type,
                profile,
                pq.to_id32(),
                None,
                pq.as_slice(),
                suri_body,
            );
        }
        if let Some(f512) = aura_id.as_falcon512() {
            return self.insert_pq_resolved(
                key_type,
                profile,
                f512.to_id32(),
                None,
                f512.as_slice(),
                suri_body,
            );
        }
        if let Some(f1024) = aura_id.as_falcon1024() {
            return self.insert_pq_resolved(
                key_type,
                profile,
                f1024.to_id32(),
                None,
                f1024.as_slice(),
                suri_body,
            );
        }
        if let Some(rot) = aura_id.as_rotating() {
            return self.insert_pq_resolved(
                key_type,
                profile,
                rot.account,
                Some(rot.generation),
                rot.public_key.as_slice(),
                suri_body,
            );
        }
        Err(())
    }

    fn insert_grandpa_id(
        &self,
        key_type: KeyTypeId,
        gran_id: &grandpa::AuthorityId,
        prefixed_profile: Option<ConsensusKeyProfile>,
        suri_body: &str,
    ) -> Result<(), ()> {
        let profile = gran_id.profile().ok_or(())?;
        if let Some(p) = prefixed_profile
            && p != profile
        {
            return Err(());
        }
        match gran_id {
            grandpa::AuthorityId::Ed25519(pk) => {
                self.insert_classical_checked(key_type, Some(profile), pk.0, suri_body, &pk.0)
            }
            grandpa::AuthorityId::Sr25519(pk) => {
                self.insert_classical_checked(key_type, Some(profile), pk.0, suri_body, &pk.0)
            }
            grandpa::AuthorityId::Ecdsa(pk) => self.insert_classical_checked(
                key_type,
                Some(profile),
                gran_id.to_id32(),
                suri_body,
                &pk.0,
            ),
            grandpa::AuthorityId::MlDsa65(pk) => self.insert_pq_resolved(
                key_type,
                profile,
                pk.to_id32(),
                None,
                pk.as_slice(),
                suri_body,
            ),
            grandpa::AuthorityId::Falcon512(pk) => self.insert_pq_resolved(
                key_type,
                profile,
                pk.to_id32(),
                None,
                pk.as_slice(),
                suri_body,
            ),
            grandpa::AuthorityId::Falcon1024(pk) => self.insert_pq_resolved(
                key_type,
                profile,
                pk.to_id32(),
                None,
                pk.as_slice(),
                suri_body,
            ),
            grandpa::AuthorityId::Rotating(rot) => self.insert_pq_resolved(
                key_type,
                profile,
                rot.account,
                Some(rot.generation),
                rot.public_key.as_slice(),
                suri_body,
            ),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use sp_application_crypto::key_types::{AURA, GRANDPA};
    use sp_consensus_grandpa::GrandpaAuthorityId as _;
    use sp_keystore::testing::MemoryKeystore;
    use sp_runtime::codec::Encode as _;
    use subtensor_pq_consensus::rotating::descriptor_account_id;

    #[test]
    fn all_eleven_key_types_persist_reload_and_sign_both_aura_and_grandpa() {
        let dir = std::env::temp_dir().join(format!(
            "subtensor-pq-keystore-11-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        let inner: KeystorePtr = Arc::new(MemoryKeystore::new());
        let ks = PqKeystore::new(inner.clone(), Some(&dir)).expect("create PqKeystore");

        let msg = b"unified-consensus-payload";
        let master = [0x33u8; 32];
        let master_hex = format!("0x{}", hex::encode(master));

        // 1-3: Classical Sr25519, Ed25519, ECDSA
        let sr_pair = sr25519::Pair::from_string("//Alice", None).expect("sr");
        let ed_pair = ed25519::Pair::from_string("//Bob", None).expect("ed");
        let ec_pair = ecdsa::Pair::from_string("//Charlie", None).expect("ec");

        ks.insert(AURA, "//Alice", &sr_pair.public().0)
            .expect("insert sr aura");
        ks.insert(GRANDPA, "//Alice", &sr_pair.public().0)
            .expect("insert sr gran");
        ks.insert(AURA, "//Bob", &ed_pair.public().0)
            .expect("insert ed aura");
        ks.insert(GRANDPA, "//Bob", &ed_pair.public().0)
            .expect("insert ed gran");
        ks.insert(AURA, "//Charlie", &ec_pair.public().0)
            .expect("insert ec aura");
        ks.insert(GRANDPA, "//Charlie", &ec_pair.public().0)
            .expect("insert ec gran");

        // 4-6: Fixed PQ (ML-DSA-65, Falcon-512, Falcon-1024)
        let mldsa_pair = mldsa65::Pair::from_suri("//Alice//mldsa").expect("mldsa");
        let f512_pair = falcon::Pair512::from_suri("//Alice//f512").expect("f512");
        let f1024_pair = falcon::Pair1024::from_suri("//Alice//f1024").expect("f1024");

        ks.insert(AURA, "//Alice//mldsa", mldsa_pair.public().as_slice())
            .expect("insert mldsa aura");
        ks.insert(GRANDPA, "//Alice//mldsa", mldsa_pair.public().as_slice())
            .expect("insert mldsa gran");
        ks.insert(AURA, "//Alice//f512", f512_pair.public().as_slice())
            .expect("insert f512 aura");
        ks.insert(GRANDPA, "//Alice//f512", f512_pair.public().as_slice())
            .expect("insert f512 gran");
        ks.insert(AURA, "//Alice//f1024", f1024_pair.public().as_slice())
            .expect("insert f1024 aura");
        ks.insert(GRANDPA, "//Alice//f1024", f1024_pair.public().as_slice())
            .expect("insert f1024 gran");

        // 7-11: Rotating (profiles 1, 3, 4, 6, 8) via Bittensor wallet master seed!
        let mut rotating_ids = Vec::new();
        for profile in [
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::RotatingFalcon512,
            ConsensusKeyProfile::RotatingFalcon1024,
        ] {
            let (_idx, desc, pk0) =
                wallet::resolve_wallet_identity_with_mode(&master, profile, true)
                    .expect("resolve rot");
            let rot = RotatingAuthorityId::new(descriptor_account_id(&desc), profile, 0, pk0)
                .expect("rot");
            let aura_id = aura::AuthorityId::from_rotating(rot.clone()).expect("aura rot");
            let gran_id = grandpa::AuthorityId::from_rotating(rot).expect("gran rot");
            ks.insert(AURA, &master_hex, aura_id.raw_bytes())
                .expect("insert rotating aura");
            ks.insert(GRANDPA, &master_hex, &gran_id.encode())
                .expect("insert rotating gran");
            rotating_ids.push((aura_id, gran_id));
        }

        // Verify disk files have 72-byte filenames and 0o600 permissions.
        let pq_dir = dir.join("pq");
        let entries: Vec<_> = fs::read_dir(&pq_dir)
            .expect("read pq dir")
            .collect::<Result<Vec<_>, _>>()
            .expect("entries");
        assert_eq!(entries.len(), 16); // 8 PQ/rotating profiles x 2 roles (Aura + GRANDPA)
        for entry in &entries {
            let name = entry.file_name().into_string().expect("utf8");
            assert_eq!(name.len(), 72);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = entry.metadata().expect("meta").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
        }

        // Reload PQ keys from disk into a fresh PqKeystore instance.
        let reloaded = PqKeystore::new(inner, Some(&dir)).expect("reload PqKeystore");

        let mut all_pairs: Vec<(aura::AuthorityId, grandpa::AuthorityId)> = vec![
            (
                aura::AuthorityId::from_sr25519(sr_pair.public()),
                grandpa::AuthorityId::from_sr25519(sr_pair.public()),
            ),
            (
                aura::AuthorityId::from_ed25519(ed_pair.public()),
                grandpa::AuthorityId::from_ed25519(ed_pair.public()),
            ),
            (
                aura::AuthorityId::from_ecdsa(ec_pair.public()),
                grandpa::AuthorityId::from_ecdsa(ec_pair.public()),
            ),
            (
                aura::AuthorityId::from_mldsa65(mldsa_pair.public()),
                grandpa::AuthorityId::from_mldsa65(mldsa_pair.public()),
            ),
            (
                aura::AuthorityId::from_falcon512(f512_pair.public()),
                grandpa::AuthorityId::from_falcon512(f512_pair.public()),
            ),
            (
                aura::AuthorityId::from_falcon1024(f1024_pair.public()),
                grandpa::AuthorityId::from_falcon1024(f1024_pair.public()),
            ),
        ];
        all_pairs.extend(rotating_ids);
        assert_eq!(all_pairs.len(), 11);

        for (aura_id, gran_id) in all_pairs {
            assert!(
                reloaded.has_keys(&[
                    (aura_id.raw_bytes().to_vec(), AURA),
                    (gran_id.raw_public_bytes().to_vec(), GRANDPA),
                ]),
                "has_keys failed for {aura_id:?}"
            );

            // Aura sign + verify
            let aura_sig_raw = reloaded
                .sign_with(AURA, aura::CRYPTO_ID, aura_id.raw_bytes(), msg)
                .expect("aura sign err")
                .expect("aura key missing");
            let aura_sig =
                aura::AuthoritySignature::try_from(aura_sig_raw).expect("valid aura sig");
            assert!(
                aura::AuthorityPair::verify(&aura_sig, msg, &aura_id),
                "aura verify failed for {aura_id:?}"
            );

            // GRANDPA sign + verify
            let gran_sig_raw = reloaded
                .sign_with(
                    GRANDPA,
                    gran_id.crypto_id(),
                    gran_id.raw_public_bytes(),
                    msg,
                )
                .expect("gran sign err")
                .expect("gran key missing");
            let gran_sig = gran_id
                .decode_signature(&gran_sig_raw)
                .expect("decode gran sig");
            assert!(
                gran_id.verify_signature(msg, &gran_sig),
                "gran verify failed for {gran_id:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safety_check_enforced_for_all_classical_and_pq_types_including_sudo_key() {
        let sr_pair = sr25519::Pair::from_string("//Alice", None).expect("sr");
        let ed_pair = ed25519::Pair::from_string("//Bob", None).expect("ed");
        let ec_pair = ecdsa::Pair::from_string("//Charlie", None).expect("ec");
        let pq_pair = mldsa65::Pair::from_suri("//Alice//mldsa").expect("pq");

        let blocked_ids = [
            sr_pair.public().0,
            ed_pair.public().0,
            sp_core::hashing::blake2_256(&ec_pair.public().0),
            pq_pair.public().to_id32(),
        ];
        let checker: AuthoritySafetyChecker = Arc::new(move |target| {
            if blocked_ids.contains(&target.account_id) {
                Err("blocked Sudo::Key".into())
            } else {
                Ok(())
            }
        });

        let inner: KeystorePtr = Arc::new(MemoryKeystore::new());
        let ks = PqKeystore::new_with_safety_check(inner, None, Some(checker)).expect("ks");

        // All 3 classical key types + PQ key MUST be blocked when they match Sudo::Key!
        assert!(ks.insert(AURA, "//Alice", &sr_pair.public().0).is_err());
        assert!(ks.insert(GRANDPA, "//Bob", &ed_pair.public().0).is_err());
        assert!(ks.insert(AURA, "//Charlie", &ec_pair.public().0).is_err());
        assert!(
            ks.insert(GRANDPA, "//Alice//mldsa", pq_pair.public().as_slice())
                .is_err()
        );

        // Non-sudo classical and PQ keys succeed.
        let ok_sr = sr25519::Pair::from_string("//Dave", None).expect("dave");
        let ok_ec = ecdsa::Pair::from_string("//Eve", None).expect("eve");
        let ok_pq = mldsa65::Pair::from_suri("//Dave//mldsa").expect("dave pq");
        ks.insert(AURA, "//Dave", &ok_sr.public().0)
            .expect("dave sr");
        ks.insert(GRANDPA, "//Eve", &ok_ec.public().0)
            .expect("eve ec");
        ks.insert(AURA, "//Dave//mldsa", ok_pq.public().as_slice())
            .expect("dave pq");
    }
}
