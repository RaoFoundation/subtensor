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

use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use rand_core::{OsRng, RngCore as _};
use scrypt::{Params as ScryptParams, scrypt};
use serde::{Deserialize, Serialize};
use sp_core::{
    crypto::{CryptoTypeId, ExposeSecret as _, KeyTypeId, SecretString},
    ecdsa, ed25519, sr25519,
};
use sp_keystore::{Error as KeystoreError, Keystore, KeystorePtr};
use sp_runtime::codec::{self, Decode as _, Encode as _};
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
const PERSISTED_KEY_VERSION_PLAINTEXT: u8 = 1;
const PERSISTED_KEY_VERSION_ENCRYPTED: u8 = 2;
const ENCRYPTED_KEY_AAD_PREFIX: &[u8] = b"subtensor-pq-keystore-v2";
const SCRYPT_LOG_N: u8 = 15;
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;

/// Authority metadata passed to [`AuthoritySafetyChecker`] before any key insertion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthoritySafetyTarget {
    /// Keystore role (`AURA`, `GRANDPA`, etc.) of the key being inserted.
    pub key_type: KeyTypeId,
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
#[serde(untagged)]
enum PersistedPqKeyFile {
    EncryptedV2 {
        version: u8,
        profile: u8,
        kdf: String,
        log_n: u8,
        r: u32,
        p: u32,
        salt_hex: String,
        nonce_hex: String,
        ciphertext_hex: String,
    },
    PlaintextV1 {
        version: u8,
        profile: u8,
        seed_hex: String,
    },
}

impl Drop for PersistedPqKeyFile {
    fn drop(&mut self) {
        if let Self::PlaintextV1 { seed_hex, .. } = self {
            seed_hex.zeroize();
        }
    }
}

/// Keystore wrapper handling all 11 Bittensor consensus key types on top of [`KeystorePtr`].
pub struct PqKeystore {
    inner: KeystorePtr,
    pq_dir: Option<PathBuf>,
    password: Option<SecretString>,
    pq_keys: RwLock<HashMap<(KeyTypeId, [u8; 32]), StoredPqKey>>,
    safety_check: Option<AuthoritySafetyChecker>,
}

impl PqKeystore {
    /// Wrap an inner keystore with optional on-disk PQ/rotating persistence under `keystore_path/pq`.
    #[cfg(test)]
    pub fn new(inner: KeystorePtr, keystore_path: Option<&Path>) -> Result<Arc<Self>, String> {
        Self::new_with_safety_check_and_password(inner, keystore_path, None, None)
    }

    /// Wrap an inner keystore with optional on-disk persistence and a live [`AuthoritySafetyChecker`].
    #[cfg(test)]
    pub fn new_with_safety_check(
        inner: KeystorePtr,
        keystore_path: Option<&Path>,
        safety_check: Option<AuthoritySafetyChecker>,
    ) -> Result<Arc<Self>, String> {
        Self::new_with_safety_check_and_password(inner, keystore_path, None, safety_check)
    }

    /// Wrap an inner keystore with optional password-protected on-disk persistence and a live
    /// [`AuthoritySafetyChecker`].
    ///
    /// When `password` is `Some(_)`, all persisted PQ/rotating session seeds are encrypted at rest
    /// with `scrypt` + `ChaCha20Poly1305` (AAD-bound to key type, profile, and fingerprint) and
    /// any plaintext v1/legacy PQ key file on disk fails closed on startup.
    pub fn new_with_safety_check_and_password(
        inner: KeystorePtr,
        keystore_path: Option<&Path>,
        password: Option<SecretString>,
        safety_check: Option<AuthoritySafetyChecker>,
    ) -> Result<Arc<Self>, String> {
        let pq_dir = keystore_path.map(|p| p.join("pq"));
        let mut loaded = HashMap::new();

        if let Some(ref dir) = pq_dir
            && dir.exists()
        {
            load_pq_dir(dir, password.as_ref(), &mut loaded)?;
        }

        Ok(Arc::new(Self {
            inner,
            pq_dir,
            password,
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
                hex::encode(target.account_id.get(..8).unwrap_or(&target.account_id)),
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
            persist_pq_seed(dir, key_type, &fp, profile, &seed, self.password.as_ref())?;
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
        // Cryptographically bind fixed PQ and generation-0 rotating authorities to the exact
        // derived account ID BEFORE running safety checks (e.g. Sudo::Key / on-curve guards) so
        // a caller cannot spoof a mismatched `account_id` to evade the Sudo guard.
        if profile.is_fixed_quantum() || (profile.is_rotating() && generation == Some(0)) {
            let desc = rotating::registration_descriptor_from_parts(profile, comm).ok_or(())?;
            if rotating::descriptor_account_id(&desc) != account_id {
                return Err(());
            }
        }
        let seed = resolve_matching_pq_seed(
            key_type,
            profile,
            &account_id,
            generation,
            expected_pk,
            suri_body,
        )?;
        self.enforce_safety(&AuthoritySafetyTarget {
            key_type,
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
        let password = self.password.as_ref().map(|p| p.expose_secret().as_str());
        if !verify_classical_suri_matches_pk(profile, suri_body, password, raw_pk) {
            log::warn!(
                target: LOG_TARGET,
                "Rejecting classical keystore insert for 0x{}: secret URI does not derive the supplied public key",
                hex::encode(account_id),
            );
            return Err(());
        }
        self.enforce_safety(&AuthoritySafetyTarget {
            key_type,
            account_id,
            profile,
            is_classical: true,
            generation: None,
            commitment: None,
        })?;
        self.inner.insert(key_type, suri_body, raw_pk)
    }
}

fn verify_classical_suri_matches_pk(
    profile: Option<ConsensusKeyProfile>,
    suri_body: &str,
    password: Option<&str>,
    raw_pk: &[u8],
) -> bool {
    use sp_core::Pair as _;
    match profile {
        Some(ConsensusKeyProfile::ClassicalSr25519) => {
            sr25519::Pair::from_string(suri_body, password)
                .is_ok_and(|pair| pair.public().0.as_slice() == raw_pk)
        }
        Some(ConsensusKeyProfile::ClassicalEd25519) => {
            ed25519::Pair::from_string(suri_body, password)
                .is_ok_and(|pair| pair.public().0.as_slice() == raw_pk)
        }
        Some(ConsensusKeyProfile::ClassicalEcdsa) => ecdsa::Pair::from_string(suri_body, password)
            .is_ok_and(|pair| pair.public().0.as_slice() == raw_pk),
        None if raw_pk.len() == 33 => ecdsa::Pair::from_string(suri_body, password)
            .is_ok_and(|pair| pair.public().0.as_slice() == raw_pk),
        None if raw_pk.len() == 32 => {
            sr25519::Pair::from_string(suri_body, password)
                .is_ok_and(|pair| pair.public().0.as_slice() == raw_pk)
                || ed25519::Pair::from_string(suri_body, password)
                    .is_ok_and(|pair| pair.public().0.as_slice() == raw_pk)
        }
        _ => false,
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

fn encrypted_key_aad(
    key_type: KeyTypeId,
    profile: ConsensusKeyProfile,
    fingerprint: &[u8; 32],
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(
        ENCRYPTED_KEY_AAD_PREFIX
            .len()
            .saturating_add(4)
            .saturating_add(1)
            .saturating_add(32),
    );
    aad.extend_from_slice(ENCRYPTED_KEY_AAD_PREFIX);
    aad.extend_from_slice(&key_type.0);
    aad.push(profile.as_u8());
    aad.extend_from_slice(fingerprint);
    aad
}

fn derive_keystore_aead_key(
    password: &SecretString,
    salt: &[u8; 32],
    log_n: u8,
    r: u32,
    p: u32,
) -> Result<Zeroizing<[u8; 32]>, String> {
    if !(10..=20).contains(&log_n) || !(1..=16).contains(&r) || !(1..=16).contains(&p) {
        return Err("invalid scrypt parameters in PQ key file".into());
    }
    let params =
        ScryptParams::new(log_n, r, p, 32).map_err(|e| format!("invalid scrypt params: {e}"))?;
    let mut key = Zeroizing::new([0u8; 32]);
    scrypt(
        password.expose_secret().as_bytes(),
        salt,
        &params,
        &mut *key,
    )
    .map_err(|e| format!("scrypt key derivation failed: {e}"))?;
    Ok(key)
}

fn decode_hex_fixed<const N: usize>(s: &str, label: &str) -> Result<[u8; N], String> {
    let trimmed = s.trim();
    let hex_body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    let bytes = hex::decode(hex_body).map_err(|e| format!("invalid hex {label}: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("{label} must be {N} bytes"))
}

fn load_pq_dir(
    dir: &Path,
    password: Option<&SecretString>,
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
        let (profile, seed) = match &file {
            PersistedPqKeyFile::EncryptedV2 {
                version,
                profile: profile_u8,
                kdf,
                log_n,
                r,
                p,
                salt_hex,
                nonce_hex,
                ciphertext_hex,
            } => {
                if *version != PERSISTED_KEY_VERSION_ENCRYPTED {
                    return Err(format!(
                        "unsupported encrypted PQ key file version {version} in {}",
                        path.display()
                    ));
                }
                let pw = password.ok_or_else(|| {
                    format!(
                        "encrypted PQ key file {} requires a keystore password",
                        path.display()
                    )
                })?;
                if kdf != "scrypt" {
                    return Err(format!(
                        "unsupported KDF '{kdf}' in PQ key file {}",
                        path.display()
                    ));
                }
                let profile = ConsensusKeyProfile::from_u8(*profile_u8)
                    .filter(|p| !p.is_classical())
                    .ok_or_else(|| {
                        format!("invalid PQ profile {profile_u8} in {}", path.display())
                    })?;
                let salt = decode_hex_fixed::<32>(salt_hex, "salt")?;
                let nonce_bytes = decode_hex_fixed::<12>(nonce_hex, "nonce")?;
                let ct_trimmed = ciphertext_hex.trim();
                let ct_hex = ct_trimmed
                    .strip_prefix("0x")
                    .or_else(|| ct_trimmed.strip_prefix("0X"))
                    .unwrap_or(ct_trimmed);
                let ciphertext = hex::decode(ct_hex)
                    .map_err(|e| format!("invalid hex ciphertext in {}: {e}", path.display()))?;
                let aead_key = derive_keystore_aead_key(pw, &salt, *log_n, *r, *p)?;
                let cipher = ChaCha20Poly1305::new((&*aead_key).into());
                let aad = encrypted_key_aad(key_type, profile, &expected_fp);
                let plaintext = Zeroizing::new(
                    cipher
                        .decrypt(
                            Nonce::from_slice(&nonce_bytes),
                            Payload {
                                msg: ciphertext.as_slice(),
                                aad: aad.as_slice(),
                            },
                        )
                        .map_err(|_| {
                            format!(
                                "failed to decrypt PQ key file {} (wrong password or corrupted file)",
                                path.display()
                            )
                        })?,
                );
                let seed_arr: [u8; 32] = plaintext.as_slice().try_into().map_err(|_| {
                    format!("decrypted PQ seed must be 32 bytes in {}", path.display())
                })?;
                (profile, Zeroizing::new(seed_arr))
            }
            PersistedPqKeyFile::PlaintextV1 {
                version,
                profile: profile_u8,
                seed_hex,
            } => {
                if *version != PERSISTED_KEY_VERSION_PLAINTEXT {
                    return Err(format!(
                        "unsupported PQ key file version {version} in {}",
                        path.display()
                    ));
                }
                if password.is_some() {
                    return Err(format!(
                        "plaintext PQ key file {} is not permitted when a keystore password is configured",
                        path.display()
                    ));
                }
                let profile = ConsensusKeyProfile::from_u8(*profile_u8)
                    .filter(|p| !p.is_classical())
                    .ok_or_else(|| {
                        format!("invalid PQ profile {profile_u8} in {}", path.display())
                    })?;
                let seed_arr = decode_hex_fixed::<32>(seed_hex, "PQ seed")?;
                (profile, Zeroizing::new(seed_arr))
            }
        };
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
                seed: *seed,
                public_key,
            },
        );
    }
    Ok(())
}

fn persist_pq_seed(
    dir: &Path,
    key_type: KeyTypeId,
    fingerprint: &[u8; 32],
    profile: ConsensusKeyProfile,
    seed: &[u8; 32],
    password: Option<&SecretString>,
) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create PQ keystore dir {}: {e}", dir.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let base_name = pq_filename(key_type, fingerprint);
    let final_path = dir.join(&base_name);
    let file_obj = if let Some(pw) = password {
        let mut salt = [0u8; 32];
        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut nonce_bytes);
        let aead_key = derive_keystore_aead_key(pw, &salt, SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P)?;
        let cipher = ChaCha20Poly1305::new((&*aead_key).into());
        let aad = encrypted_key_aad(key_type, profile, fingerprint);
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: seed.as_slice(),
                    aad: aad.as_slice(),
                },
            )
            .map_err(|_| "failed to encrypt PQ seed".to_string())?;
        PersistedPqKeyFile::EncryptedV2 {
            version: PERSISTED_KEY_VERSION_ENCRYPTED,
            profile: profile.as_u8(),
            kdf: "scrypt".to_string(),
            log_n: SCRYPT_LOG_N,
            r: SCRYPT_R,
            p: SCRYPT_P,
            salt_hex: format!("0x{}", hex::encode(salt)),
            nonce_hex: format!("0x{}", hex::encode(nonce_bytes)),
            ciphertext_hex: format!("0x{}", hex::encode(ciphertext)),
        }
    } else {
        PersistedPqKeyFile::PlaintextV1 {
            version: PERSISTED_KEY_VERSION_PLAINTEXT,
            profile: profile.as_u8(),
            seed_hex: format!("0x{}", hex::encode(seed)),
        }
    };
    let content = Zeroizing::new(
        serde_json::to_string(&file_obj)
            .map_err(|e| format!("failed to serialize PQ seed: {e}"))?,
    );

    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600);
    }

    let (tmp_path, mut file) = {
        let mut created = None;
        for _ in 0..16 {
            let mut suffix = [0u8; 16];
            OsRng.fill_bytes(&mut suffix);
            let candidate = dir.join(format!(".{base_name}.{}.tmp", hex::encode(suffix)));
            match open_opts.open(&candidate) {
                Ok(f) => {
                    created = Some((candidate, f));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("failed to open temp PQ key file: {e}")),
            }
        }
        created.ok_or_else(|| "failed to allocate unique temp PQ key file".to_string())?
    };

    let write_res = (|| -> Result<(), String> {
        file.write_all(content.as_bytes())
            .map_err(|e| format!("failed to write temp PQ key file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync temp PQ key file: {e}"))?;
        drop(file);
        fs::rename(&tmp_path, &final_path)
            .map_err(|e| format!("failed to commit PQ key file {}: {e}", final_path.display()))?;
        #[cfg(unix)]
        if let Ok(dir_handle) = fs::File::open(dir) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Split an optional `<profile>:` prefix (e.g. `falcon512://Alice` or `rotating-sr25519:<mnemonic>`)
/// from the underlying wallet secret (BIP39 mnemonic, 32-byte hex seed, or dev `//` SURI).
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

/// Resolve the exact concrete 32-byte signing key seed matching `(profile, expected_account,
/// generation, expected_pk)` from any standard Bittensor wallet secret (BIP39 mnemonic with
/// optional `///password`, raw 32-byte hex seed, or dev `//` SURI), matching `sdk/bittensor-core`
/// byte-for-byte.
fn resolve_matching_pq_seed(
    _key_type: KeyTypeId,
    profile: ConsensusKeyProfile,
    expected_account: &[u8; 32],
    generation: Option<u64>,
    expected_pk: &[u8],
    suri_body: &str,
) -> Result<Zeroizing<[u8; 32]>, ()> {
    wallet::resolve_wallet_seed_matching_pk(
        profile,
        expected_account,
        generation,
        expected_pk,
        suri_body,
    )
    .map_err(|_| ())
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
        public_keys
            .iter()
            .all(|(pk, key_type)| self.has_single_key(pk, *key_type))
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

const CURVE_CHECK_PROBE: &[u8] = b"subtensor-keystore-curve-check-v1";

impl PqKeystore {
    /// Verify actual curve ownership on both `MemoryKeystore` and production `LocalKeystore`:
    /// `LocalKeystore::public_keys<T>` does not re-derive from the stored SURI, so we confirm
    /// with a probe signature and verify it against the expected public key.
    fn has_sr25519_key(&self, key_type: KeyTypeId, pk: &sr25519::Public) -> bool {
        if !self.inner.has_keys(&[(pk.0.to_vec(), key_type)]) {
            return false;
        }
        matches!(
            self.inner.sr25519_sign(key_type, pk, CURVE_CHECK_PROBE),
            Ok(Some(sig)) if <sr25519::Pair as sp_core::Pair>::verify(&sig, CURVE_CHECK_PROBE, pk)
        )
    }

    fn has_ed25519_key(&self, key_type: KeyTypeId, pk: &ed25519::Public) -> bool {
        if !self.inner.has_keys(&[(pk.0.to_vec(), key_type)]) {
            return false;
        }
        matches!(
            self.inner.ed25519_sign(key_type, pk, CURVE_CHECK_PROBE),
            Ok(Some(sig)) if <ed25519::Pair as sp_core::Pair>::verify(&sig, CURVE_CHECK_PROBE, pk)
        )
    }

    fn has_ecdsa_key(&self, key_type: KeyTypeId, pk: &ecdsa::Public) -> bool {
        if !self.inner.has_keys(&[(pk.0.to_vec(), key_type)]) {
            return false;
        }
        matches!(
            self.inner.ecdsa_sign(key_type, pk, CURVE_CHECK_PROBE),
            Ok(Some(sig)) if <ecdsa::Pair as sp_core::Pair>::verify(&sig, CURVE_CHECK_PROBE, pk)
        )
    }

    fn has_aura_id(&self, key_type: KeyTypeId, aura_id: &aura::AuthorityId) -> bool {
        if let Some(sr) = aura_id.as_sr25519() {
            return self.has_sr25519_key(key_type, &sr);
        }
        if let Some(ed) = aura_id.as_ed25519() {
            return self.has_ed25519_key(key_type, &ed);
        }
        if let Some(ec) = aura_id.as_ecdsa() {
            return self.has_ecdsa_key(key_type, &ec);
        }
        if let Some(pq) = aura_id.as_mldsa65() {
            return self.has_pq_key(key_type, ConsensusKeyProfile::FixedMlDsa65, pq.as_slice());
        }
        if let Some(f512) = aura_id.as_falcon512() {
            return self.has_pq_key(
                key_type,
                ConsensusKeyProfile::FixedFalcon512,
                f512.as_slice(),
            );
        }
        if let Some(f1024) = aura_id.as_falcon1024() {
            return self.has_pq_key(
                key_type,
                ConsensusKeyProfile::FixedFalcon1024,
                f1024.as_slice(),
            );
        }
        if let Some(rot) = aura_id.as_rotating()
            && let Some(profile) = rot.consensus_profile()
        {
            return self.has_pq_key(key_type, profile, rot.public_key.as_slice());
        }
        false
    }

    fn has_grandpa_id(&self, key_type: KeyTypeId, gran_id: &grandpa::AuthorityId) -> bool {
        match gran_id {
            grandpa::AuthorityId::Ed25519(pk) => self.has_ed25519_key(key_type, pk),
            grandpa::AuthorityId::Sr25519(pk) => self.has_sr25519_key(key_type, pk),
            grandpa::AuthorityId::Ecdsa(pk) => self.has_ecdsa_key(key_type, pk),
            grandpa::AuthorityId::MlDsa65(pk) => {
                self.has_pq_key(key_type, ConsensusKeyProfile::FixedMlDsa65, pk.as_slice())
            }
            grandpa::AuthorityId::Falcon512(pk) => {
                self.has_pq_key(key_type, ConsensusKeyProfile::FixedFalcon512, pk.as_slice())
            }
            grandpa::AuthorityId::Falcon1024(pk) => self.has_pq_key(
                key_type,
                ConsensusKeyProfile::FixedFalcon1024,
                pk.as_slice(),
            ),
            grandpa::AuthorityId::Rotating(rot) => rot.consensus_profile().is_some_and(|profile| {
                self.has_pq_key(key_type, profile, rot.public_key.as_slice())
            }),
        }
    }

    /// Normalize lookup inputs identically to `insert` so `author_hasKey`, `author_hasSessionKeys`,
    /// and GRANDPA voter discovery ALWAYS perform strict scheme- and curve-aware matching without
    /// cross-scheme false positives.
    fn has_single_key(&self, pk: &[u8], key_type: KeyTypeId) -> bool {
        if key_type != sp_application_crypto::key_types::GRANDPA
            && pk.len() == aura::RAW_PUBLIC_LEN
            && let Ok(aura_id) = aura::AuthorityId::from_raw_bytes(pk)
        {
            return self.has_aura_id(key_type, &aura_id);
        }
        if key_type == sp_application_crypto::key_types::GRANDPA {
            if let Ok(gran_id) = grandpa::AuthorityId::decode(&mut &pk[..])
                && gran_id.encode() == pk
            {
                return self.has_grandpa_id(key_type, &gran_id);
            }
            if let Ok(pk32) = <[u8; 32]>::try_from(pk) {
                return self.has_ed25519_key(key_type, &ed25519::Public::from_raw(pk32));
            }
            if pk.len() == 33
                && matches!(pk.first().copied(), Some(0x02 | 0x03))
                && let Ok(pk33) = <[u8; 33]>::try_from(pk)
            {
                return self.has_ecdsa_key(key_type, &ecdsa::Public::from_raw(pk33));
            }
            if pk.len() == mldsa65::PUBLIC_KEY_LEN {
                return self.has_pq_key(key_type, ConsensusKeyProfile::FixedMlDsa65, pk);
            }
            if pk.len() == falcon::PUBLIC_KEY_LEN_512 {
                return self.has_pq_key(key_type, ConsensusKeyProfile::FixedFalcon512, pk);
            }
            if pk.len() == falcon::PUBLIC_KEY_LEN_1024 {
                return self.has_pq_key(key_type, ConsensusKeyProfile::FixedFalcon1024, pk);
            }
            return false;
        }
        if key_type == sp_application_crypto::key_types::AURA {
            if let Ok(aura_id) = aura::AuthorityId::decode(&mut &pk[..])
                && aura_id.encode() == pk
            {
                return self.has_aura_id(key_type, &aura_id);
            }
            if let Ok(pk32) = <[u8; 32]>::try_from(pk) {
                return self.has_sr25519_key(key_type, &sr25519::Public::from_raw(pk32));
            }
            if pk.len() == 33
                && matches!(pk.first().copied(), Some(0x02 | 0x03))
                && let Ok(pk33) = <[u8; 33]>::try_from(pk)
            {
                return self.has_ecdsa_key(key_type, &ecdsa::Public::from_raw(pk33));
            }
            if pk.len() == mldsa65::PUBLIC_KEY_LEN {
                return self.has_pq_key(key_type, ConsensusKeyProfile::FixedMlDsa65, pk);
            }
            if pk.len() == falcon::PUBLIC_KEY_LEN_512 {
                return self.has_pq_key(key_type, ConsensusKeyProfile::FixedFalcon512, pk);
            }
            if pk.len() == falcon::PUBLIC_KEY_LEN_1024 {
                return self.has_pq_key(key_type, ConsensusKeyProfile::FixedFalcon1024, pk);
            }
            return false;
        }
        if let Ok(aura_id) = aura::AuthorityId::decode(&mut &pk[..])
            && aura_id.encode() == pk
        {
            return self.has_aura_id(key_type, &aura_id);
        }
        if let Ok(gran_id) = grandpa::AuthorityId::decode(&mut &pk[..])
            && gran_id.encode() == pk
        {
            return self.has_grandpa_id(key_type, &gran_id);
        }
        if self.has_any_pq_key_matching_pk(key_type, pk) {
            return true;
        }
        if self.inner.has_keys(&[(pk.to_vec(), key_type)]) {
            return true;
        }
        false
    }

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

    /// Insert a consensus key for ANY of the 11 Bittensor key types directly from a standard
    /// wallet secret (BIP39 mnemonic, 32-byte hex seed, or dev `//` SURI) through the exact same
    /// [`Keystore::insert`] path as `author_insertKey`.
    ///
    /// Returns the SCALE-encoded `AuthorityId` (or raw classical public key for non-Aura/GRANDPA
    /// key types) that was inserted.
    pub fn insert_wallet_key(
        &self,
        key_type: KeyTypeId,
        profile: ConsensusKeyProfile,
        suri: &str,
        generation: u64,
        off_curve: bool,
    ) -> Result<Vec<u8>, String> {
        use sp_core::Pair as _;

        let trimmed = suri.trim();
        let is_grandpa = key_type == sp_application_crypto::key_types::GRANDPA;
        let is_aura = key_type == sp_application_crypto::key_types::AURA;

        if profile.is_classical() {
            let (prefixed_suri, id_bytes) = match profile {
                ConsensusKeyProfile::ClassicalSr25519 => {
                    let pair = sr25519::Pair::from_string(trimmed, None)
                        .map_err(|e| format!("invalid Sr25519 SURI: {e:?}"))?;
                    let pk = pair.public();
                    let bytes = if is_grandpa {
                        grandpa::AuthorityId::from_sr25519(pk).encode()
                    } else if is_aura {
                        aura::AuthorityId::from_sr25519(pk).encode()
                    } else {
                        pk.0.to_vec()
                    };
                    (format!("sr25519:{trimmed}"), bytes)
                }
                ConsensusKeyProfile::ClassicalEd25519 => {
                    let pair = ed25519::Pair::from_string(trimmed, None)
                        .map_err(|e| format!("invalid Ed25519 SURI: {e:?}"))?;
                    let pk = pair.public();
                    let bytes = if is_grandpa {
                        grandpa::AuthorityId::from_ed25519(pk).encode()
                    } else if is_aura {
                        aura::AuthorityId::from_ed25519(pk).encode()
                    } else {
                        pk.0.to_vec()
                    };
                    (format!("ed25519:{trimmed}"), bytes)
                }
                ConsensusKeyProfile::ClassicalEcdsa => {
                    let pair = ecdsa::Pair::from_string(trimmed, None)
                        .map_err(|e| format!("invalid ECDSA SURI: {e:?}"))?;
                    let pk = pair.public();
                    let bytes = if is_grandpa {
                        grandpa::AuthorityId::from_ecdsa(pk).encode()
                    } else if is_aura {
                        aura::AuthorityId::from_ecdsa(pk).encode()
                    } else {
                        pk.0.to_vec()
                    };
                    (format!("ecdsa:{trimmed}"), bytes)
                }
                _ => return Err("unexpected non-classical profile".into()),
            };
            self.insert(key_type, &prefixed_suri, &id_bytes)
                .map_err(|_| "failed to insert classical key into keystore".to_string())?;
            return Ok(id_bytes);
        }

        let master = wallet::master_seed_from_secret(profile, trimmed).map_err(str::to_string)?;
        let id_bytes = if profile.is_fixed_quantum() {
            let (_idx, _desc, pk) =
                wallet::resolve_wallet_identity_with_mode(&master, profile, off_curve)
                    .map_err(str::to_string)?;
            match profile {
                ConsensusKeyProfile::FixedMlDsa65 => {
                    let arr: [u8; mldsa65::PUBLIC_KEY_LEN] = pk
                        .as_slice()
                        .try_into()
                        .map_err(|_| "invalid ML-DSA-65 public key length")?;
                    let pk_t = mldsa65::Public::from_raw(arr);
                    if is_grandpa {
                        grandpa::AuthorityId::from_mldsa65(pk_t).encode()
                    } else {
                        aura::AuthorityId::from_mldsa65(pk_t).encode()
                    }
                }
                ConsensusKeyProfile::FixedFalcon512 => {
                    let arr: [u8; falcon::PUBLIC_KEY_LEN_512] = pk
                        .as_slice()
                        .try_into()
                        .map_err(|_| "invalid Falcon-512 public key length")?;
                    let pk_t = falcon::Public512::from_raw(arr);
                    if is_grandpa {
                        grandpa::AuthorityId::from_falcon512(pk_t).encode()
                    } else {
                        aura::AuthorityId::from_falcon512(pk_t).encode()
                    }
                }
                ConsensusKeyProfile::FixedFalcon1024 => {
                    let arr: [u8; falcon::PUBLIC_KEY_LEN_1024] = pk
                        .as_slice()
                        .try_into()
                        .map_err(|_| "invalid Falcon-1024 public key length")?;
                    let pk_t = falcon::Public1024::from_raw(arr);
                    if is_grandpa {
                        grandpa::AuthorityId::from_falcon1024(pk_t).encode()
                    } else {
                        aura::AuthorityId::from_falcon1024(pk_t).encode()
                    }
                }
                _ => return Err("unexpected non-fixed PQ profile".into()),
            }
        } else {
            let (_idx, desc0, _pk0) =
                wallet::resolve_wallet_identity_with_mode(&master, profile, true)
                    .map_err(str::to_string)?;
            let account = rotating::descriptor_account_id(&desc0);
            let gen_seed =
                wallet::derive_wallet_seed(&master, profile, generation).map_err(str::to_string)?;
            let pk =
                wallet::derive_public_key_from_seed(profile, &gen_seed).map_err(str::to_string)?;
            let rot = RotatingAuthorityId::new(account, profile, generation, pk)
                .map_err(str::to_string)?;
            if is_grandpa {
                grandpa::AuthorityId::from_rotating(rot)
                    .map_err(str::to_string)?
                    .encode()
            } else {
                aura::AuthorityId::from_rotating(rot)
                    .map_err(str::to_string)?
                    .encode()
            }
        };

        self.insert(key_type, trimmed, &id_bytes)
            .map_err(|_| "failed to insert PQ/rotating key into keystore".to_string())?;
        Ok(id_bytes)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use sp_application_crypto::key_types::{AURA, GRANDPA};
    use sp_consensus_grandpa::GrandpaAuthorityId as _;
    use sp_core::Pair as _;
    use sp_keystore::testing::MemoryKeystore;
    use subtensor_pq_consensus::rotating::descriptor_account_id;

    fn find_off_curve_wallet(
        profile: ConsensusKeyProfile,
        seed_base: u8,
    ) -> ([u8; 32], [u8; 32], Vec<u8>) {
        for attempt in 0u32..512 {
            let mut secret = [seed_base; 32];
            secret[..4].copy_from_slice(&attempt.to_le_bytes());
            if let Ok((_idx, desc, pk0)) =
                wallet::resolve_wallet_identity_with_mode(&secret, profile, true)
                && subtensor_pq_consensus::rejects_legacy_public_keys(&descriptor_account_id(&desc))
            {
                return (secret, descriptor_account_id(&desc), pk0);
            }
        }
        panic!("could not find off-curve wallet seed for {profile:?}");
    }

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

        // 1-3: Classical Sr25519, Ed25519, ECDSA
        let sr_pair = sr25519::Pair::from_string("//Alice", None).expect("sr");
        let ed_pair = ed25519::Pair::from_string("//Bob", None).expect("ed");
        let ec_pair = ecdsa::Pair::from_string("//Charlie", None).expect("ec");

        ks.insert(AURA, "//Alice", &sr_pair.public().0)
            .expect("insert sr aura");
        ks.insert(GRANDPA, "sr25519://Alice", &sr_pair.public().0)
            .expect("insert sr gran");
        ks.insert(AURA, "ed25519://Bob", &ed_pair.public().0)
            .expect("insert ed aura");
        ks.insert(GRANDPA, "//Bob", &ed_pair.public().0)
            .expect("insert ed gran");
        ks.insert(AURA, "//Charlie", &ec_pair.public().0)
            .expect("insert ec aura");
        ks.insert(GRANDPA, "//Charlie", &ec_pair.public().0)
            .expect("insert ec gran");

        // 4-6: Fixed PQ (ML-DSA-65, Falcon-512, Falcon-1024) via standard wallet 24-word mnemonic!
        let pq_mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        let mut fixed_ids = Vec::new();
        for profile in [
            ConsensusKeyProfile::FixedMlDsa65,
            ConsensusKeyProfile::FixedFalcon512,
            ConsensusKeyProfile::FixedFalcon1024,
        ] {
            let aura_encoded = ks
                .insert_wallet_key(AURA, profile, pq_mnemonic, 0, true)
                .expect("insert fixed pq aura from mnemonic");
            let gran_encoded = ks
                .insert_wallet_key(GRANDPA, profile, pq_mnemonic, 0, true)
                .expect("insert fixed pq gran from mnemonic");
            let aura_id = aura::AuthorityId::decode(&mut aura_encoded.as_slice()).expect("aura");
            let gran_id = grandpa::AuthorityId::decode(&mut gran_encoded.as_slice()).expect("gran");
            fixed_ids.push((aura_id, gran_id));
        }

        // 7-11: Rotating (profiles 1, 3, 4, 6, 8) via standard wallet hex seeds & mnemonics!
        let mut rotating_ids = Vec::new();
        for profile in [
            ConsensusKeyProfile::RotatingSr25519,
            ConsensusKeyProfile::RotatingEd25519,
            ConsensusKeyProfile::RotatingMlDsa65,
            ConsensusKeyProfile::RotatingFalcon512,
            ConsensusKeyProfile::RotatingFalcon1024,
        ] {
            let (aura_seed, aura_acct, aura_pk0) = find_off_curve_wallet(profile, 0x33);
            let (gran_seed, gran_acct, gran_pk0) = find_off_curve_wallet(profile, 0x44);
            let aura_rot =
                RotatingAuthorityId::new(aura_acct, profile, 0, aura_pk0).expect("aura rot");
            let gran_rot =
                RotatingAuthorityId::new(gran_acct, profile, 0, gran_pk0).expect("gran rot");
            let aura_id = aura::AuthorityId::from_rotating(aura_rot).expect("aura rot");
            let gran_id = grandpa::AuthorityId::from_rotating(gran_rot).expect("gran rot");
            let aura_suri = format!("0x{}", hex::encode(aura_seed));
            let gran_suri = format!("0x{}", hex::encode(gran_seed));
            ks.insert(AURA, &aura_suri, aura_id.raw_bytes())
                .expect("insert rotating aura from wallet seed");
            ks.insert(GRANDPA, &gran_suri, &gran_id.encode())
                .expect("insert rotating gran from wallet seed");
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
        ];
        all_pairs.extend(fixed_ids);
        all_pairs.extend(rotating_ids);
        assert_eq!(all_pairs.len(), 11);

        for (aura_id, gran_id) in all_pairs {
            assert!(
                reloaded.has_keys(&[
                    (aura_id.raw_bytes().to_vec(), AURA),
                    (aura_id.encode(), AURA),
                    (gran_id.encode(), GRANDPA),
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

        // Strict raw-key curve/scheme isolation (M3): Sr25519 in GRANDPA must NOT match raw 32B Ed25519 lookup,
        // and Ed25519 in AURA must NOT match raw 32B Sr25519 lookup.
        assert!(!reloaded.has_keys(&[(sr_pair.public().0.to_vec(), GRANDPA)]));
        assert!(!reloaded.has_keys(&[(ed_pair.public().0.to_vec(), AURA)]));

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

    #[test]
    fn accepts_wallet_mnemonics_and_seeds_and_rejects_mismatched_gen0_account() {
        let inner: KeystorePtr = Arc::new(MemoryKeystore::new());
        let ks = PqKeystore::new(inner, None).expect("ks");

        // Standard 24-word PQ wallet mnemonic & raw 32-byte wallet seed MUST BOTH work identically to sr/ed!
        let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
        let master_from_m =
            wallet::master_seed_from_secret(ConsensusKeyProfile::RotatingMlDsa65, mnemonic)
                .expect("master from mnemonic");
        let (_idx, m_desc, m_pk0) = wallet::resolve_wallet_identity_with_mode(
            &master_from_m,
            ConsensusKeyProfile::RotatingMlDsa65,
            true,
        )
        .expect("mnemonic identity");
        let m_rot = RotatingAuthorityId::new(
            descriptor_account_id(&m_desc),
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            m_pk0.clone(),
        )
        .expect("m_rot");
        let m_aura = aura::AuthorityId::from_rotating(m_rot.clone()).expect("m_aura");
        let m_gran = grandpa::AuthorityId::from_rotating(m_rot).expect("m_gran");
        ks.insert(AURA, mnemonic, m_aura.raw_bytes())
            .expect("mnemonic rotating ML-DSA-65 AURA insert");
        ks.insert(GRANDPA, mnemonic, &m_gran.encode())
            .expect("mnemonic rotating ML-DSA-65 GRANDPA insert");

        let (wallet_master, w_acct, w_pk0) =
            find_off_curve_wallet(ConsensusKeyProfile::RotatingMlDsa65, 0x99);
        let wallet_master_hex = format!("0x{}", hex::encode(wallet_master));
        let w_rot =
            RotatingAuthorityId::new(w_acct, ConsensusKeyProfile::RotatingMlDsa65, 0, w_pk0)
                .expect("w_rot");
        let w_aura = aura::AuthorityId::from_rotating(w_rot.clone()).expect("w_aura");
        let w_gran = grandpa::AuthorityId::from_rotating(w_rot).expect("w_gran");
        ks.insert(AURA, &wallet_master_hex, w_aura.raw_bytes())
            .expect("hex seed rotating ML-DSA-65 AURA insert");
        ks.insert(GRANDPA, &wallet_master_hex, &w_gran.encode())
            .expect("hex seed rotating ML-DSA-65 GRANDPA insert");

        // Mismatched `rot.account` on gen-0 rotating authority MUST be rejected BEFORE safety check runs!
        let safety_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = safety_called.clone();
        let checker: AuthoritySafetyChecker = Arc::new(move |_| {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        let ks_guarded =
            PqKeystore::new_with_safety_check(Arc::new(MemoryKeystore::new()), None, Some(checker))
                .expect("ks guarded");
        let spoofed_rot = RotatingAuthorityId::new(
            [0xEEu8; 32], // does NOT match gen-0 derived account!
            ConsensusKeyProfile::RotatingMlDsa65,
            0,
            m_pk0,
        )
        .expect("spoofed rot");
        let spoofed_aura = aura::AuthorityId::from_rotating(spoofed_rot).expect("spoofed aura");
        assert!(
            ks_guarded
                .insert(AURA, mnemonic, spoofed_aura.raw_bytes())
                .is_err()
        );
        assert!(
            !safety_called.load(std::sync::atomic::Ordering::SeqCst),
            "spoofed gen-0 account must fail binding check before safety checker"
        );
    }

    #[test]
    fn password_protected_pq_keystore_encrypts_at_rest_and_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "subtensor-pq-keystore-pw-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        let pw = SecretString::from("correct-horse-battery-staple".to_string());
        let wrong_pw = SecretString::from("wrong-password".to_string());
        let (wallet_seed, acct, pk0) =
            find_off_curve_wallet(ConsensusKeyProfile::RotatingFalcon512, 0x5A);
        let rot = RotatingAuthorityId::new(acct, ConsensusKeyProfile::RotatingFalcon512, 0, pk0)
            .expect("rot");
        let gran_id = grandpa::AuthorityId::from_rotating(rot).expect("gran");
        let uri = format!("0x{}", hex::encode(wallet_seed));

        let ks = PqKeystore::new_with_safety_check_and_password(
            Arc::new(MemoryKeystore::new()),
            Some(&dir),
            Some(pw.clone()),
            None,
        )
        .expect("create encrypted ks");
        ks.insert(GRANDPA, &uri, &gran_id.encode())
            .expect("insert encrypted");

        // Verify persisted file on disk is encrypted v2 JSON without any plaintext `seed_hex`.
        let entries: Vec<_> = fs::read_dir(dir.join("pq"))
            .expect("read pq dir")
            .collect::<Result<Vec<_>, _>>()
            .expect("entries");
        assert_eq!(entries.len(), 1);
        let first_entry = entries.first().expect("one keyfile");
        let raw_on_disk = fs::read_to_string(first_entry.path()).expect("read keyfile");
        assert!(!raw_on_disk.contains("seed_hex"));
        assert!(raw_on_disk.contains("\"ciphertext_hex\""));
        assert!(raw_on_disk.contains("\"kdf\":\"scrypt\""));

        // Missing password MUST fail closed!
        assert!(
            PqKeystore::new_with_safety_check_and_password(
                Arc::new(MemoryKeystore::new()),
                Some(&dir),
                None,
                None,
            )
            .is_err()
        );
        // Wrong password MUST fail closed!
        assert!(
            PqKeystore::new_with_safety_check_and_password(
                Arc::new(MemoryKeystore::new()),
                Some(&dir),
                Some(wrong_pw),
                None,
            )
            .is_err()
        );
        // Correct password reloads and signs cleanly!
        let reloaded = PqKeystore::new_with_safety_check_and_password(
            Arc::new(MemoryKeystore::new()),
            Some(&dir),
            Some(pw.clone()),
            None,
        )
        .expect("reload with correct pw");
        assert!(reloaded.has_keys(&[(gran_id.encode(), GRANDPA)]));
        let sig_raw = reloaded
            .sign_with(
                GRANDPA,
                gran_id.crypto_id(),
                gran_id.raw_public_bytes(),
                b"pw-msg",
            )
            .expect("sign")
            .expect("sig");
        let sig = gran_id.decode_signature(&sig_raw).expect("decode sig");
        assert!(gran_id.verify_signature(b"pw-msg", &sig));

        // Plaintext v1 file on disk MUST fail closed when a password is configured!
        let dir_plain = std::env::temp_dir().join(format!(
            "subtensor-pq-keystore-plain-fail-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir_plain);
        let ks_plain =
            PqKeystore::new(Arc::new(MemoryKeystore::new()), Some(&dir_plain)).expect("plain ks");
        ks_plain
            .insert(GRANDPA, &uri, &gran_id.encode())
            .expect("insert plain");
        assert!(
            PqKeystore::new_with_safety_check_and_password(
                Arc::new(MemoryKeystore::new()),
                Some(&dir_plain),
                Some(pw),
                None,
            )
            .is_err(),
            "plaintext PQ key file must fail closed when keystore password is configured"
        );

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir_plain);
    }

    #[test]
    fn prefixed_wallet_secret_with_raw_rotating_pubkeys_inserts_cleanly() {
        let ks = PqKeystore::new(Arc::new(MemoryKeystore::new()), None).expect("ks");

        // Rotating ML-DSA-65 wallet seed inserted with raw 1952-byte gen-0 public key.
        let (ml_secret, ml_acct, ml_pk0) =
            find_off_curve_wallet(ConsensusKeyProfile::RotatingMlDsa65, 0x42);
        let ml_uri = format!("rotating-mldsa65:0x{}", hex::encode(ml_secret));
        ks.insert(AURA, &ml_uri, &ml_pk0)
            .expect("raw gen-0 rotating ML-DSA pubkey with profile prefix must succeed");
        let ml_rot =
            RotatingAuthorityId::new(ml_acct, ConsensusKeyProfile::RotatingMlDsa65, 0, ml_pk0)
                .expect("rot");
        let ml_aura = aura::AuthorityId::from_rotating(ml_rot).expect("aura");
        assert!(ks.has_keys(&[(ml_aura.raw_bytes().to_vec(), AURA)]));
        let sig_raw = ks
            .sign_with(AURA, aura::CRYPTO_ID, ml_aura.raw_bytes(), b"rot-ml")
            .expect("sign")
            .expect("sig");
        let sig = aura::AuthoritySignature::decode(&mut sig_raw.as_slice()).expect("decode");
        assert!(aura::AuthorityPair::verify(&sig, b"rot-ml", &ml_aura));

        // Rotating classical Sr25519 wallet seed inserted with raw 32-byte gen-0 public key.
        let (sr_secret, sr_acct, sr_pk0) =
            find_off_curve_wallet(ConsensusKeyProfile::RotatingSr25519, 0x43);
        let sr_uri = format!("rotating-sr25519:0x{}", hex::encode(sr_secret));
        ks.insert(AURA, &sr_uri, &sr_pk0)
            .expect("raw gen-0 rotating Sr25519 pubkey with profile prefix must succeed");
        let sr_rot =
            RotatingAuthorityId::new(sr_acct, ConsensusKeyProfile::RotatingSr25519, 0, sr_pk0)
                .expect("rot");
        let sr_aura = aura::AuthorityId::from_rotating(sr_rot).expect("aura");
        assert!(ks.has_keys(&[(sr_aura.raw_bytes().to_vec(), AURA)]));
        let sr_sig_raw = ks
            .sign_with(AURA, aura::CRYPTO_ID, sr_aura.raw_bytes(), b"rot-sr")
            .expect("sign")
            .expect("sig");
        let sr_sig = aura::AuthoritySignature::decode(&mut sr_sig_raw.as_slice()).expect("decode");
        assert!(aura::AuthorityPair::verify(&sr_sig, b"rot-sr", &sr_aura));
    }

    #[test]
    fn concurrent_encrypted_imports_do_not_corrupt_persisted_key() {
        let mut nonce = [0u8; 8];
        OsRng.fill_bytes(&mut nonce);
        let dir =
            std::env::temp_dir().join(format!("pq-keystore-concurrent-{}", hex::encode(nonce)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let pw = SecretString::from("concurrent-import-test-pw".to_string());
        let (wallet_seed, acct, pk0) =
            find_off_curve_wallet(ConsensusKeyProfile::RotatingFalcon512, 0x6B);
        let rot = RotatingAuthorityId::new(acct, ConsensusKeyProfile::RotatingFalcon512, 0, pk0)
            .expect("rot");
        let gran_id = grandpa::AuthorityId::from_rotating(rot).expect("gran");
        let uri = format!("0x{}", hex::encode(wallet_seed));
        let encoded_id = gran_id.encode();

        let ks = Arc::new(
            PqKeystore::new_with_safety_check_and_password(
                Arc::new(MemoryKeystore::new()),
                Some(&dir),
                Some(pw.clone()),
                None,
            )
            .expect("create ks"),
        );

        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::with_capacity(8);
        for _ in 0..8 {
            let ks_c = Arc::clone(&ks);
            let b_c = Arc::clone(&barrier);
            let uri_c = uri.clone();
            let id_c = encoded_id.clone();
            handles.push(std::thread::spawn(move || {
                b_c.wait();
                for _ in 0..3 {
                    ks_c.insert(GRANDPA, &uri_c, &id_c)
                        .expect("concurrent encrypted insert must succeed");
                }
            }));
        }
        for h in handles {
            h.join().expect("worker panicked");
        }

        // Exactly one final key file and zero leftover temp files must exist on disk.
        let entries: Vec<_> = fs::read_dir(dir.join("pq"))
            .expect("read pq dir")
            .collect::<Result<Vec<_>, _>>()
            .expect("entries");
        assert_eq!(
            entries.len(),
            1,
            "expected only the final key file, no leftover temp files"
        );

        // Reopening with password must cleanly decrypt and verify signatures.
        let reloaded = PqKeystore::new_with_safety_check_and_password(
            Arc::new(MemoryKeystore::new()),
            Some(&dir),
            Some(pw),
            None,
        )
        .expect("reloaded keystore must remain valid after concurrent imports");
        assert!(reloaded.has_keys(&[(encoded_id, GRANDPA)]));
        let sig_raw = reloaded
            .sign_with(
                GRANDPA,
                gran_id.crypto_id(),
                gran_id.raw_public_bytes(),
                b"concurrent-msg",
            )
            .expect("sign")
            .expect("sig");
        let sig = gran_id.decode_signature(&sig_raw).expect("decode sig");
        assert!(gran_id.verify_signature(b"concurrent-msg", &sig));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classical_insert_rejects_mismatched_suri_before_safety_check_or_persistence() {
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_c = Arc::clone(&called);
        let checker: AuthoritySafetyChecker = Arc::new(move |_| {
            called_c.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        let ks =
            PqKeystore::new_with_safety_check(Arc::new(MemoryKeystore::new()), None, Some(checker))
                .expect("create ks");

        // Mismatched Sr25519 / Ed25519 / ECDSA pubkey vs SURI MUST fail BEFORE calling safety_check.
        let bob_sr = sp_core::sr25519::Pair::from_string("//Bob", None)
            .unwrap()
            .public();
        let bob_ed = sp_core::ed25519::Pair::from_string("//Bob", None)
            .unwrap()
            .public();
        let bob_ec = sp_core::ecdsa::Pair::from_string("//Bob", None)
            .unwrap()
            .public();

        assert!(ks.insert(AURA, "//Alice", bob_sr.as_ref()).is_err());
        assert!(ks.insert(GRANDPA, "//Alice", bob_ed.as_ref()).is_err());
        assert!(ks.insert(AURA, "ecdsa://Alice", bob_ec.as_ref()).is_err());
        assert!(
            !called.load(std::sync::atomic::Ordering::SeqCst),
            "safety check must not be invoked when classical SURI does not match public key"
        );
        assert!(!ks.has_keys(&[(bob_sr.0.to_vec(), AURA)]));
        assert!(!ks.has_keys(&[(bob_ed.0.to_vec(), GRANDPA)]));
        assert!(!ks.has_keys(&[(bob_ec.0.to_vec(), AURA)]));

        // Matching SURI succeeds and invokes safety_check.
        let alice_sr = sp_core::sr25519::Pair::from_string("//Alice", None)
            .unwrap()
            .public();
        ks.insert(AURA, "//Alice", alice_sr.as_ref())
            .expect("matching Sr25519 SURI must succeed");
        assert!(called.load(std::sync::atomic::Ordering::SeqCst));
        let encoded_aura = aura::AuthorityId::from_sr25519(alice_sr).encode();
        assert!(ks.has_keys(&[(encoded_aura, AURA)]));
        // Curve-awareness: an Sr25519 key stored under AURA must NOT match tagged Ed25519(same_bytes).
        let wrong_curve =
            aura::AuthorityId::from_ed25519(sp_core::ed25519::Public::from_raw(alice_sr.0))
                .encode();
        assert!(!ks.has_keys(&[(wrong_curve, AURA)]));
    }

    #[test]
    fn local_keystore_has_keys_rejects_wrong_curve_sr25519_ed25519_collisions() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pq-keystore-local-curve-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let local = Arc::new(sc_keystore::LocalKeystore::open(&dir, None).expect("open local ks"));
        let ks = PqKeystore::new(local, Some(dir.as_path())).expect("wrap local ks");

        let alice_sr = sp_core::sr25519::Pair::from_string("//Alice", None)
            .unwrap()
            .public();
        let alice_ed = sp_core::ed25519::Pair::from_string("//Alice", None)
            .unwrap()
            .public();
        ks.insert(AURA, "//Alice", alice_sr.as_ref())
            .expect("insert Sr25519 AURA");
        ks.insert(GRANDPA, "//Alice", alice_ed.as_ref())
            .expect("insert Ed25519 GRANDPA");

        // Correct curves match on production LocalKeystore.
        assert!(ks.has_keys(&[(aura::AuthorityId::from_sr25519(alice_sr).encode(), AURA)]));
        assert!(ks.has_keys(&[(
            grandpa::AuthorityId::from_ed25519(alice_ed).encode(),
            GRANDPA
        )]));

        // Wrong curves MUST be rejected even though LocalKeystore::public_keys<T> returns raw bytes.
        let sr_as_ed_aura =
            aura::AuthorityId::from_ed25519(sp_core::ed25519::Public::from_raw(alice_sr.0))
                .encode();
        let ed_as_sr_gran =
            grandpa::AuthorityId::from_sr25519(sp_core::sr25519::Public::from_raw(alice_ed.0))
                .encode();
        assert!(!ks.has_keys(&[(sr_as_ed_aura, AURA)]));
        assert!(!ks.has_keys(&[(ed_as_sr_gran, GRANDPA)]));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
