//! PQ migration keys authorize an existing classical account, not a new PQ account.
//! This deliberately reuses HashedAccounts' low-level ML-DSA-65 implementation
//! without using its rotating account descriptor or signature envelope.

use bip39::Mnemonic;
use blake2::{digest::consts::U32, Blake2b, Digest};
use fips205::{
    slh_dsa_shake_128s as slh,
    traits::{KeyGen as _, SerDes as _, Signer as _, Verifier as _},
};
use rand_core::{OsRng, RngCore};
use sha3::{
    digest::{ExtendableOutput, Update, XofReader},
    Shake256,
};
use subtensor_hashed::mldsa;
#[cfg(feature = "host")]
use zeroize::Zeroize;
use zeroize::Zeroizing;

use crate::error::CoreError;

pub const PQ_TRANSACTION_CONTEXT: &[u8] = b"bittensor/pq-keys/v1/transaction";
/// Runtime `SubtensorSignature::PqMlDsa65` variant index.
pub const PQ_MIGRATION_SIGNATURE_VERSION: u8 = 3;
/// Runtime `SubtensorSignature::PqSlhDsaShake128s` variant index.
pub const PQ_SLH_MIGRATION_SIGNATURE_VERSION: u8 = 6;
/// Runtime `SubtensorSignature::PqMlDsa44` variant index (Sudo/governance PQ key).
pub const PQ_ML_DSA_44_SIGNATURE_VERSION: u8 = 8;
pub const PQ_ML_DSA_44_PUBLIC_KEY_LEN: usize = 1312;
pub const PQ_ML_DSA_44_SIGNATURE_LEN: usize = 2420;
pub const PQ_ML_DSA_44_KEY_TYPE: &str = "ml-dsa-44";
const ML_DSA_44_DERIVATION_DOMAIN: &[u8] = b"bittensor/ml-dsa-44";
const ML_DSA_44_BINDING_CONTEXT: &[u8; 27] = b"bittensor/pq-bind/ml-dsa-44";
pub const PQ_SLH_PUBLIC_KEY_LEN: usize = slh::PK_LEN;
pub const PQ_SLH_SIGNATURE_LEN: usize = slh::SIG_LEN;
pub const PQ_SLH_KEY_TYPE: &str = "slh-dsa-shake-128s";
const SLH_DERIVATION_DOMAIN: &[u8] = b"bittensor/slh-dsa-shake-128s/v1";
const SLH_BINDING_CONTEXT: &[u8; 36] = b"bittensor/pq-bind/slh-dsa-shake-128s";
/// This is a wire-signature version, not a HashedAccounts wallet crypto type.
pub const CRYPTO_PQ_MIGRATION: u8 = PQ_MIGRATION_SIGNATURE_VERSION;
const DERIVATION_DOMAIN: &[u8] = b"bittensor/ml-dsa-65";
pub const PQ_PUBLIC_KEY_LEN: usize = mldsa::PUBLIC_KEY_LEN;
pub const PQ_SIGNATURE_LEN: usize = mldsa::SIGNATURE_LEN;

fn crypto_err(message: impl Into<String>) -> CoreError {
    CoreError::Crypto(message.into())
}

/// Derive the FIPS 204 ξ input from a Substrate mini secret or raw 32-byte seed.
pub fn derive_pq_seed(mini_secret: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut hasher = Blake2b::<U32>::new();
    Digest::update(&mut hasher, mini_secret);
    Digest::update(&mut hasher, DERIVATION_DOMAIN);
    Zeroizing::new(hasher.finalize().into())
}

/// Recover a mini secret using the runtime's exact entropy/PBKDF2 convention.
pub fn mini_secret_from_mnemonic(
    mnemonic: &str,
    password: Option<&str>,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let parsed = Mnemonic::parse_normalized(mnemonic)
        .map_err(|error| crypto_err(format!("invalid mnemonic: {error}")))?;
    let (entropy, len) = parsed.to_entropy_array();
    let entropy = Zeroizing::new(entropy);
    let secret = substrate_bip39::mini_secret_from_entropy(
        entropy
            .get(..len)
            .ok_or_else(|| crypto_err("invalid mnemonic entropy"))?,
        password.unwrap_or(""),
    )
    .map_err(|error| crypto_err(format!("invalid mnemonic: {error:?}")))?;
    Ok(Zeroizing::new(*secret.as_bytes()))
}

/// Maximum SURI derivation junctions accepted by the ZK proving guest (`pq-mnemonic-statement`).
pub const MAX_SURI_JUNCTIONS: usize = 16;

/// Parse and canonicalize a Substrate SURI junction suffix (e.g. `""`, `"//hard"`,
/// `"/soft"`, `"//01"` == `"//1"`), enforcing `MAX_SURI_JUNCTIONS` so the host never
/// writes destination wallets for paths the proving guest would reject.
pub(crate) fn canonical_suri_junctions(suri_path: &str) -> Result<Vec<(u8, [u8; 32])>, CoreError> {
    use sp_core::crypto::DeriveJunction;
    if suri_path.is_empty() {
        return Ok(Vec::new());
    }
    if suri_path.contains("///") {
        return Err(crypto_err(
            "pass SURI password separately rather than inside derivation_path",
        ));
    }
    if !suri_path.starts_with('/') {
        return Err(crypto_err(
            "Substrate SURI derivation path must be empty or start with '/'",
        ));
    }
    let mut out = Vec::new();
    let mut rest = suri_path;
    while !rest.is_empty() {
        let (hard, after_slash) = if let Some(s) = rest.strip_prefix("//") {
            (true, s)
        } else if let Some(s) = rest.strip_prefix('/') {
            (false, s)
        } else {
            return Err(crypto_err("invalid SURI path separator"));
        };
        let end = after_slash.find('/').unwrap_or(after_slash.len());
        let segment = &after_slash[..end];
        if segment.is_empty() {
            return Err(crypto_err("empty SURI junction segment"));
        }
        let junction = if hard {
            DeriveJunction::from(segment).harden()
        } else {
            DeriveJunction::from(segment)
        };
        out.push((u8::from(hard), *junction.inner()));
        if out.len() > MAX_SURI_JUNCTIONS {
            return Err(crypto_err(format!(
                "Substrate SURI derivation path exceeds the {MAX_SURI_JUNCTIONS}-junction limit"
            )));
        }
        rest = &after_slash[end..];
    }
    Ok(out)
}

/// Derive a Substrate Sr25519 (`classical_scheme = 0`) or Ed25519 (`classical_scheme = 1`)
/// 32-byte AccountId from a BIP-39 mnemonic, optional password (`///...`), and SURI junction
/// suffix (`""`, `"//hard"`, `"/soft"`, `"//0/1//Alice"`).
pub fn derive_substrate_suri_address(
    mnemonic: &str,
    password: Option<&str>,
    suri_path: &str,
    classical_scheme: u8,
) -> Result<[u8; 32], CoreError> {
    use sp_core::Pair as _;
    let _ = canonical_suri_junctions(suri_path)?;
    let parsed = Mnemonic::parse_normalized(mnemonic)
        .map_err(|error| crypto_err(format!("invalid mnemonic: {error}")))?;
    let suri = Zeroizing::new(format!("{parsed}{suri_path}"));
    let pass = password.filter(|p| !p.is_empty());
    match classical_scheme {
        0 => sp_core::sr25519::Pair::from_string(&suri, pass)
            .map(|pair| pair.public().0)
            .map_err(|error| crypto_err(format!("invalid sr25519 SURI: {error:?}"))),
        1 => sp_core::ed25519::Pair::from_string(&suri, pass)
            .map(|pair| pair.public().0)
            .map_err(|error| crypto_err(format!("invalid ed25519 SURI: {error:?}"))),
        _ => Err(crypto_err("unsupported Substrate classical scheme")),
    }
}

/// Derive a deterministic 32-byte PQ seed from a Substrate mnemonic, optional password,
/// SURI derivation path, and classical scheme. For bare mnemonics (empty `suri_path`),
/// this matches `derive_pq_seed(mini_secret_from_mnemonic(mnemonic, password))` identically.
/// Equivalent SURI spellings (such as `//1` and `//01`) normalize to the same canonical
/// junctions and derive the exact same PQ seed.
pub fn derive_substrate_suri_pq_seed(
    mnemonic: &str,
    password: Option<&str>,
    suri_path: &str,
    classical_scheme: u8,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let mini = mini_secret_from_mnemonic(mnemonic, password)?;
    if suri_path.is_empty() {
        return Ok(derive_pq_seed(&mini));
    }
    let junctions = canonical_suri_junctions(suri_path)?;
    // Validate the SURI path & scheme before deriving.
    let _ = derive_substrate_suri_address(mnemonic, password, suri_path, classical_scheme)?;
    let mut hasher = Blake2b::<U32>::new();
    Digest::update(&mut hasher, b"bittensor/pq-suri-seed/v1");
    Digest::update(&mut hasher, [classical_scheme]);
    Digest::update(&mut hasher, mini.as_slice());
    Digest::update(&mut hasher, (junctions.len() as u32).to_le_bytes());
    for (hard, chain_code) in &junctions {
        Digest::update(&mut hasher, [*hard]);
        Digest::update(&mut hasher, chain_code);
    }
    Ok(Zeroizing::new(hasher.finalize().into()))
}

/// An ML-DSA-65 migration key. Its transaction address is the original bound
/// AccountId32, never a hash or descriptor derived from the PQ public key.
#[derive(Clone)]
pub struct PqMigrationKeypair {
    seed: Zeroizing<[u8; 32]>,
    public: mldsa::PublicKeyBytes,
}

impl PqMigrationKeypair {
    /// Generate an independent PQ secret for derived or hardware-backed EC keys.
    /// This secret is not recoverable from the source account's mnemonic.
    pub fn generate() -> Result<Self, CoreError> {
        let mut seed = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(seed.as_mut())
            .map_err(|_| crypto_err("PQ key generation randomness unavailable"))?;
        Self::from_pq_seed_ref(&seed)
    }

    pub fn from_mini_secret(mini_secret: &[u8; 32]) -> Result<Self, CoreError> {
        let seed = derive_pq_seed(mini_secret);
        let public = mldsa::public_key_from_seed(&seed).map_err(crypto_err)?;
        Ok(Self { seed, public })
    }

    /// Construct from a borrowed 32-byte PQ seed without copying an unzeroized array.
    #[doc(hidden)]
    pub fn from_pq_seed_ref(seed: &[u8; 32]) -> Result<Self, CoreError> {
        let seed = Zeroizing::new(*seed);
        let public = mldsa::public_key_from_seed(&seed).map_err(crypto_err)?;
        Ok(Self { seed, public })
    }

    /// Preserve ξ when moving between Rust keyfile/signer surfaces. This is
    /// not a public derivation API: callers should normally use mini secrets.
    #[doc(hidden)]
    pub fn from_pq_seed(seed: [u8; 32]) -> Result<Self, CoreError> {
        let seed = Zeroizing::new(seed);
        Self::from_pq_seed_ref(&seed)
    }

    #[doc(hidden)]
    pub fn pq_seed_bytes(&self) -> Zeroizing<[u8; 32]> {
        self.seed.clone()
    }

    pub fn p384_rolling_keypair(&self, index: u32) -> super::P384RollingKeypair {
        super::P384RollingKeypair::from_pq_seed(&self.seed, index)
    }

    pub fn recover_p384_rolling(
        &self,
        expected_commitment: [u8; 32],
        start_index: u32,
        max_steps: u32,
    ) -> Option<super::P384RollingKeypair> {
        super::P384RollingKeypair::recover_from(
            self.seed.as_slice(),
            expected_commitment,
            start_index,
            max_steps,
        )
    }

    pub fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> Result<Self, CoreError> {
        Self::from_mini_secret(&mini_secret_from_mnemonic(mnemonic, password)? as &[u8; 32])
    }

    pub fn public_key(&self) -> &mldsa::PublicKeyBytes {
        &self.public
    }

    pub fn sign_ec_binding(
        &self,
        genesis_hash: [u8; 32],
        account: [u8; 32],
    ) -> Result<mldsa::SignatureBytes, CoreError> {
        let mut randomness = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(randomness.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        sign_ec_binding_with_randomness(self, genesis_hash, account, &randomness)
    }

    /// Sign the complete `(call, extensions, implicit)` encoding without hashing
    /// payloads over 256 bytes. The caller provides the original bound address.
    pub fn sign_for_address(
        &self,
        address: [u8; 32],
        payload: &[u8],
    ) -> Result<PqMigrationSignature, CoreError> {
        let mut random = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(random.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        self.sign_for_address_with_randomness(address, payload, &random)
    }

    pub fn sign_for_address_with_commitment_reveal(
        &self,
        address: [u8; 32],
        payload: &[u8],
    ) -> Result<Vec<u8>, CoreError> {
        let mut random = Zeroizing::new([0; 32]);
        OsRng
            .try_fill_bytes(random.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        let signature = mldsa::sign_message(&self.seed, payload, PQ_TRANSACTION_CONTEXT, &random)
            .map_err(crypto_err)?;
        let mut encoded = address.to_vec();
        codec::Encode::encode_to(&self.public.as_slice(), &mut encoded);
        codec::Encode::encode_to(&signature.as_slice(), &mut encoded);
        Ok(encoded)
    }

    pub fn sign_for_address_with_randomness(
        &self,
        address: [u8; 32],
        payload: &[u8],
        randomness: &[u8; 32],
    ) -> Result<PqMigrationSignature, CoreError> {
        let sig = mldsa::sign_message(&self.seed, payload, PQ_TRANSACTION_CONTEXT, randomness)
            .map_err(crypto_err)?;
        Ok(PqMigrationSignature {
            signer: address,
            sig,
        })
    }
}

/// Exact PQ signature fields; SCALE adds variant byte 3 and the bounded-vec
/// length prefix when the runtime signature enum is encoded by the codec.
#[derive(codec::Encode)]
pub struct PqMigrationSignature {
    pub signer: [u8; 32],
    pub sig: mldsa::SignatureBytes,
}

pub fn verify_pq_transaction(
    public: &mldsa::PublicKeyBytes,
    payload: &[u8],
    signature: &mldsa::SignatureBytes,
) -> bool {
    mldsa::verify_message(public, payload, PQ_TRANSACTION_CONTEXT, signature)
}

/// Sign the pallet's exact pre-freeze EC binding payload.
pub fn sign_ec_binding_with_randomness(
    key: &PqMigrationKeypair,
    genesis_hash: [u8; 32],
    account: [u8; 32],
    randomness: &[u8; 32],
) -> Result<mldsa::SignatureBytes, CoreError> {
    use codec::Encode;
    let payload = (
        sp_core::H256(genesis_hash),
        sp_core::crypto::AccountId32::new(account),
        b"bittensor/pq-bind",
    )
        .encode();
    mldsa::sign_message(&key.seed, &payload, PQ_TRANSACTION_CONTEXT, randomness).map_err(crypto_err)
}

/// Verify the pallet's exact pre-freeze EC binding payload.
pub fn verify_ec_binding(
    public: &mldsa::PublicKeyBytes,
    genesis_hash: [u8; 32],
    account: [u8; 32],
    signature: &mldsa::SignatureBytes,
) -> bool {
    use codec::Encode;
    let payload = (
        sp_core::H256(genesis_hash),
        sp_core::crypto::AccountId32::new(account),
        b"bittensor/pq-bind",
    )
        .encode();
    mldsa::verify_message(public, &payload, PQ_TRANSACTION_CONTEXT, signature)
}

#[cfg(feature = "host")]
#[derive(serde::Serialize, serde::Deserialize)]
struct PqKeyfileJson {
    #[serde(rename = "accountId")]
    account_id: String,
    #[serde(rename = "ss58Address", default)]
    ss58_address: Option<String>,
    #[serde(rename = "pqPublicKey")]
    pq_public_key: String,
    #[serde(rename = "secretSeed")]
    secret_seed: String,
    #[serde(rename = "cryptoType")]
    crypto_type: u8,
    #[serde(rename = "keyType")]
    key_type: String,
    version: u64,
}

#[cfg(feature = "host")]
impl Drop for PqKeyfileJson {
    fn drop(&mut self) {
        self.secret_seed.zeroize();
    }
}

#[cfg(feature = "host")]
fn decode_hex_field(encoded: &str) -> Result<Vec<u8>, CoreError> {
    hex::decode(encoded.trim_start_matches("0x"))
        .map_err(|_| CoreError::Keyfile("invalid PQ migration keyfile".into()))
}

#[cfg(feature = "host")]
fn decode_secret_hex_field(encoded: &str) -> Result<Zeroizing<Vec<u8>>, CoreError> {
    hex::decode(encoded.trim_start_matches("0x"))
        .map(Zeroizing::new)
        .map_err(|_| CoreError::Keyfile("invalid PQ migration keyfile".into()))
}

#[cfg(feature = "host")]
fn encode_prefixed_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 + bytes.len().saturating_mul(2));
    out.push_str("0x");
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(feature = "host")]
pub fn pq_keyfile_data(
    key: &PqMigrationKeypair,
    address: [u8; 32],
    ss58_format: u16,
) -> Result<Zeroizing<Vec<u8>>, CoreError> {
    // Store only the derived seed; the source mini secret is never serialized.
    // Encode the seed directly into `PqKeyfileJson::secret_seed` (which zeroizes on Drop)
    // without allocating an intermediate unzeroized `hex::encode` String (#110).
    let keyfile = PqKeyfileJson {
        account_id: format!("0x{}", hex::encode(address)),
        ss58_address: Some(super::ss58_from_public(address, ss58_format)),
        pq_public_key: format!("0x{}", hex::encode(key.public)),
        secret_seed: encode_prefixed_hex(key.seed.as_slice()),
        crypto_type: super::CRYPTO_SR25519,
        key_type: "pqMigrationMlDsa65".into(),
        version: 1,
    };
    serde_json::to_vec(&keyfile)
        .map(Zeroizing::new)
        .map_err(|error| CoreError::Keyfile(error.to_string()))
}

#[cfg(feature = "host")]
pub fn pq_keypair_from_keyfile_data(
    data: &[u8],
    expected_address: Option<[u8; 32]>,
) -> Result<(PqMigrationKeypair, [u8; 32]), CoreError> {
    let keyfile: PqKeyfileJson = serde_json::from_slice(data)
        .map_err(|error| CoreError::Keyfile(format!("invalid PQ keyfile: {error}")))?;
    let invalid = || CoreError::Keyfile("invalid PQ migration keyfile".into());
    if keyfile.key_type != "pqMigrationMlDsa65"
        || keyfile.version != 1
        || keyfile.crypto_type != super::CRYPTO_SR25519
    {
        return Err(invalid());
    }
    let address: [u8; 32] = decode_hex_field(&keyfile.account_id)?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    if expected_address.is_some_and(|expected| expected != address) {
        return Err(CoreError::Keyfile(
            "PQ keyfile does not match the requested bound address".into(),
        ));
    }
    let public: mldsa::PublicKeyBytes = decode_hex_field(&keyfile.pq_public_key)?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    let raw_seed = decode_secret_hex_field(&keyfile.secret_seed)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    if raw_seed.len() != 32 {
        return Err(invalid());
    }
    seed.copy_from_slice(&raw_seed);
    if mldsa::public_key_from_seed(&seed).map_err(crypto_err)? != public {
        return Err(CoreError::Keyfile(
            "PQ keyfile public key does not match its secret seed".into(),
        ));
    }
    if let Some(stored) = keyfile.ss58_address.as_deref() {
        if stored != super::ss58_from_public(address, super::DEFAULT_SS58_FORMAT)
            && super::public_key_from_ss58(stored)? != address
        {
            return Err(CoreError::Keyfile("PQ keyfile address mismatch".into()));
        }
    }
    Ok((PqMigrationKeypair { seed, public }, address))
}

/// Derive the three 16-byte FIPS 205 seeds in one domain-separated SHAKE256 pass.
pub fn derive_slh_pq_seed(mini_secret: &[u8; 32]) -> Zeroizing<[u8; 48]> {
    let mut hasher = Shake256::default();
    hasher.update(SLH_DERIVATION_DOMAIN);
    hasher.update(mini_secret);
    let mut seed = Zeroizing::new([0u8; 48]);
    hasher.finalize_xof().read(seed.as_mut());
    seed
}

fn slh_keypair_from_seed(seed: &[u8; 48]) -> (slh::PrivateKey, [u8; 32]) {
    let mut seeds = Zeroizing::new([[0u8; 16]; 3]);
    for (destination, source) in seeds.iter_mut().zip(seed.as_chunks::<16>().0) {
        destination.copy_from_slice(source);
    }
    let (public, private) = slh::KG::keygen_from_seed::<16>(&seeds[0], &seeds[1], &seeds[2]);
    (private, public.into_bytes())
}

/// An SLH-DSA-SHAKE-128s key bound to the original classical AccountId32.
pub struct SlhPqMigrationKeypair {
    seed: Zeroizing<[u8; 48]>,
    private: slh::PrivateKey,
    public: [u8; PQ_SLH_PUBLIC_KEY_LEN],
}

impl Clone for SlhPqMigrationKeypair {
    fn clone(&self) -> Self {
        Self::from_pq_seed_ref(&self.seed)
    }
}

impl SlhPqMigrationKeypair {
    /// Generate an independent PQ seed for derived or hardware-backed EC keys.
    pub fn generate() -> Result<Self, CoreError> {
        let mut seed = Zeroizing::new([0u8; 48]);
        OsRng
            .try_fill_bytes(seed.as_mut())
            .map_err(|_| crypto_err("PQ key generation randomness unavailable"))?;
        Ok(Self::from_pq_seed_ref(&seed))
    }

    pub fn from_mini_secret(mini_secret: &[u8; 32]) -> Self {
        let seed = derive_slh_pq_seed(mini_secret);
        Self::from_pq_seed_ref(&seed)
    }

    #[doc(hidden)]
    pub fn from_pq_seed_ref(seed: &[u8; 48]) -> Self {
        let seed = Zeroizing::new(*seed);
        let (private, public) = slh_keypair_from_seed(&seed);
        Self {
            seed,
            private,
            public,
        }
    }

    #[doc(hidden)]
    pub fn from_pq_seed(seed: [u8; 48]) -> Self {
        let seed = Zeroizing::new(seed);
        Self::from_pq_seed_ref(&seed)
    }

    pub fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> Result<Self, CoreError> {
        Ok(Self::from_mini_secret(&*mini_secret_from_mnemonic(
            mnemonic, password,
        )?))
    }

    pub fn public_key(&self) -> &[u8; PQ_SLH_PUBLIC_KEY_LEN] {
        &self.public
    }

    #[doc(hidden)]
    pub fn pq_seed_bytes(&self) -> Zeroizing<[u8; 48]> {
        self.seed.clone()
    }

    fn sign(
        &self,
        message: &[u8],
        context: &[u8],
    ) -> Result<[u8; PQ_SLH_SIGNATURE_LEN], CoreError> {
        self.private
            .try_sign_with_rng(&mut OsRng, message, context, true)
            .map_err(crypto_err)
    }

    pub fn sign_ec_binding(
        &self,
        genesis_hash: [u8; 32],
        account: [u8; 32],
    ) -> Result<[u8; PQ_SLH_SIGNATURE_LEN], CoreError> {
        self.sign(
            &slh_binding_payload(genesis_hash, account),
            PQ_TRANSACTION_CONTEXT,
        )
    }

    pub fn sign_for_address(
        &self,
        address: [u8; 32],
        payload: &[u8],
    ) -> Result<SlhPqMigrationSignature, CoreError> {
        Ok(SlhPqMigrationSignature {
            signer: address,
            sig: self.sign(payload, PQ_TRANSACTION_CONTEXT)?,
        })
    }
}

#[derive(codec::Encode)]
pub struct SlhPqMigrationSignature {
    pub signer: [u8; 32],
    pub sig: [u8; PQ_SLH_SIGNATURE_LEN],
}

fn slh_binding_payload(genesis_hash: [u8; 32], account: [u8; 32]) -> Vec<u8> {
    use codec::Encode;
    (
        sp_core::H256(genesis_hash),
        sp_core::crypto::AccountId32::new(account),
        SLH_BINDING_CONTEXT,
    )
        .encode()
}

pub fn verify_slh_pq_transaction(
    public: &[u8; PQ_SLH_PUBLIC_KEY_LEN],
    payload: &[u8],
    signature: &[u8; PQ_SLH_SIGNATURE_LEN],
) -> bool {
    slh::PublicKey::try_from_bytes(*public)
        .is_ok_and(|public| public.verify(payload, signature, PQ_TRANSACTION_CONTEXT))
}

pub fn verify_slh_ec_binding(
    public: &[u8; PQ_SLH_PUBLIC_KEY_LEN],
    genesis_hash: [u8; 32],
    account: [u8; 32],
    signature: &[u8; PQ_SLH_SIGNATURE_LEN],
) -> bool {
    slh::PublicKey::try_from_bytes(*public).is_ok_and(|public| {
        public.verify(
            &slh_binding_payload(genesis_hash, account),
            signature,
            PQ_TRANSACTION_CONTEXT,
        )
    })
}

#[cfg(feature = "host")]
pub fn slh_pq_keyfile_data(
    key: &SlhPqMigrationKeypair,
    address: [u8; 32],
    ss58_format: u16,
) -> Result<Zeroizing<Vec<u8>>, CoreError> {
    let keyfile = PqKeyfileJson {
        account_id: format!("0x{}", hex::encode(address)),
        ss58_address: Some(super::ss58_from_public(address, ss58_format)),
        pq_public_key: format!("0x{}", hex::encode(key.public)),
        secret_seed: encode_prefixed_hex(key.seed.as_slice()),
        crypto_type: super::CRYPTO_SR25519,
        key_type: "pqMigrationSlhDsaShake128s".into(),
        version: 1,
    };
    serde_json::to_vec(&keyfile)
        .map(Zeroizing::new)
        .map_err(|error| CoreError::Keyfile(error.to_string()))
}

#[cfg(feature = "host")]
pub fn slh_pq_keypair_from_keyfile_data(
    data: &[u8],
    expected_address: Option<[u8; 32]>,
) -> Result<(SlhPqMigrationKeypair, [u8; 32]), CoreError> {
    let keyfile: PqKeyfileJson = serde_json::from_slice(data)
        .map_err(|error| CoreError::Keyfile(format!("invalid PQ keyfile: {error}")))?;
    let invalid = || CoreError::Keyfile("invalid SLH PQ migration keyfile".into());
    if keyfile.key_type != "pqMigrationSlhDsaShake128s"
        || keyfile.version != 1
        || keyfile.crypto_type != super::CRYPTO_SR25519
    {
        return Err(invalid());
    }
    let address: [u8; 32] = decode_hex_field(&keyfile.account_id)?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    if expected_address.is_some_and(|expected| expected != address) {
        return Err(CoreError::Keyfile(
            "PQ keyfile does not match the requested bound address".into(),
        ));
    }
    let public: [u8; PQ_SLH_PUBLIC_KEY_LEN] = decode_hex_field(&keyfile.pq_public_key)?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    let raw_seed = decode_secret_hex_field(&keyfile.secret_seed)?;
    let mut seed = Zeroizing::new([0u8; 48]);
    if raw_seed.len() != 48 {
        return Err(invalid());
    }
    seed.copy_from_slice(&raw_seed);
    let key = SlhPqMigrationKeypair::from_pq_seed_ref(&seed);
    if key.public != public {
        return Err(CoreError::Keyfile(
            "PQ keyfile public key does not match its secret seed".into(),
        ));
    }
    if let Some(stored) = keyfile.ss58_address.as_deref() {
        if super::public_key_from_ss58(stored)? != address {
            return Err(CoreError::Keyfile("PQ keyfile address mismatch".into()));
        }
    }
    Ok((key, address))
}

/// Derive FIPS 204 ML-DSA-44 ξ from a Substrate mini secret or raw 32-byte seed.
pub fn derive_ml_dsa_44_seed(mini_secret: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut hasher = Blake2b::<U32>::new();
    Digest::update(&mut hasher, mini_secret);
    Digest::update(&mut hasher, ML_DSA_44_DERIVATION_DOMAIN);
    Zeroizing::new(hasher.finalize().into())
}

fn ml_dsa_44_public_from_seed(seed: &[u8; 32]) -> [u8; PQ_ML_DSA_44_PUBLIC_KEY_LEN] {
    use fips204::traits::{KeyGen as _, SerDes as _};
    let (public, _) = fips204::ml_dsa_44::KG::keygen_from_seed(seed);
    public.into_bytes()
}

/// An ML-DSA-44 governance/Sudo key bound directly to `Sudo::Key` via `bind_sudo_pq_key`.
#[derive(Clone)]
pub struct MlDsa44PqMigrationKeypair {
    seed: Zeroizing<[u8; 32]>,
    public: [u8; PQ_ML_DSA_44_PUBLIC_KEY_LEN],
}

impl MlDsa44PqMigrationKeypair {
    pub fn generate() -> Result<Self, CoreError> {
        let mut seed = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(seed.as_mut())
            .map_err(|_| crypto_err("PQ key generation randomness unavailable"))?;
        Ok(Self::from_pq_seed_ref(&seed))
    }

    pub fn from_mini_secret(mini_secret: &[u8; 32]) -> Self {
        let seed = derive_ml_dsa_44_seed(mini_secret);
        Self::from_pq_seed_ref(&seed)
    }

    #[doc(hidden)]
    pub fn from_pq_seed_ref(seed: &[u8; 32]) -> Self {
        let seed = Zeroizing::new(*seed);
        let public = ml_dsa_44_public_from_seed(&seed);
        Self { seed, public }
    }

    pub fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> Result<Self, CoreError> {
        Ok(Self::from_mini_secret(&*mini_secret_from_mnemonic(
            mnemonic, password,
        )?))
    }

    pub fn public_key(&self) -> &[u8; PQ_ML_DSA_44_PUBLIC_KEY_LEN] {
        &self.public
    }

    #[doc(hidden)]
    pub fn pq_seed_bytes(&self) -> Zeroizing<[u8; 32]> {
        self.seed.clone()
    }

    pub fn sign_sudo_binding(
        &self,
        genesis_hash: [u8; 32],
        account: [u8; 32],
    ) -> Result<[u8; PQ_ML_DSA_44_SIGNATURE_LEN], CoreError> {
        let mut randomness = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(randomness.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        self.sign_message_with_randomness(
            &ml_dsa_44_binding_payload(genesis_hash, account),
            &randomness,
        )
    }

    pub fn sign_for_address(
        &self,
        address: [u8; 32],
        payload: &[u8],
    ) -> Result<MlDsa44PqMigrationSignature, CoreError> {
        let mut randomness = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(randomness.as_mut())
            .map_err(|_| crypto_err("PQ signing randomness unavailable"))?;
        let sig = self.sign_message_with_randomness(payload, &randomness)?;
        Ok(MlDsa44PqMigrationSignature {
            signer: address,
            sig,
        })
    }

    pub fn sign_message_with_randomness(
        &self,
        message: &[u8],
        randomness: &[u8; 32],
    ) -> Result<[u8; PQ_ML_DSA_44_SIGNATURE_LEN], CoreError> {
        use fips204::traits::{KeyGen as _, Signer as _};
        let (_, private) = fips204::ml_dsa_44::KG::keygen_from_seed(&self.seed);
        private
            .try_sign_with_seed(randomness, message, PQ_TRANSACTION_CONTEXT)
            .map_err(crypto_err)
    }
}

#[derive(codec::Encode)]
pub struct MlDsa44PqMigrationSignature {
    pub signer: [u8; 32],
    pub sig: [u8; PQ_ML_DSA_44_SIGNATURE_LEN],
}

fn ml_dsa_44_binding_payload(genesis_hash: [u8; 32], account: [u8; 32]) -> Vec<u8> {
    use codec::Encode;
    (
        sp_core::H256(genesis_hash),
        sp_core::crypto::AccountId32::new(account),
        ML_DSA_44_BINDING_CONTEXT,
    )
        .encode()
}

pub fn verify_ml_dsa_44_pq_transaction(
    public: &[u8; PQ_ML_DSA_44_PUBLIC_KEY_LEN],
    payload: &[u8],
    signature: &[u8; PQ_ML_DSA_44_SIGNATURE_LEN],
) -> bool {
    use fips204::traits::{SerDes as _, Verifier as _};
    fips204::ml_dsa_44::PublicKey::try_from_bytes(*public)
        .is_ok_and(|key| key.verify(payload, signature, PQ_TRANSACTION_CONTEXT))
}

pub fn verify_ml_dsa_44_sudo_binding(
    public: &[u8; PQ_ML_DSA_44_PUBLIC_KEY_LEN],
    genesis_hash: [u8; 32],
    account: [u8; 32],
    signature: &[u8; PQ_ML_DSA_44_SIGNATURE_LEN],
) -> bool {
    use fips204::traits::{SerDes as _, Verifier as _};
    fips204::ml_dsa_44::PublicKey::try_from_bytes(*public).is_ok_and(|key| {
        key.verify(
            &ml_dsa_44_binding_payload(genesis_hash, account),
            signature,
            PQ_TRANSACTION_CONTEXT,
        )
    })
}

#[cfg(feature = "host")]
pub fn ml_dsa_44_pq_keyfile_data(
    key: &MlDsa44PqMigrationKeypair,
    address: [u8; 32],
    ss58_format: u16,
) -> Result<Zeroizing<Vec<u8>>, CoreError> {
    let keyfile = PqKeyfileJson {
        account_id: format!("0x{}", hex::encode(address)),
        ss58_address: Some(super::ss58_from_public(address, ss58_format)),
        pq_public_key: format!("0x{}", hex::encode(key.public)),
        secret_seed: encode_prefixed_hex(key.seed.as_slice()),
        crypto_type: super::CRYPTO_SR25519,
        key_type: "pqMigrationMlDsa44".into(),
        version: 1,
    };
    serde_json::to_vec(&keyfile)
        .map(Zeroizing::new)
        .map_err(|error| CoreError::Keyfile(error.to_string()))
}

#[cfg(feature = "host")]
pub fn ml_dsa_44_pq_keypair_from_keyfile_data(
    data: &[u8],
    expected_address: Option<[u8; 32]>,
) -> Result<(MlDsa44PqMigrationKeypair, [u8; 32]), CoreError> {
    let keyfile: PqKeyfileJson = serde_json::from_slice(data)
        .map_err(|error| CoreError::Keyfile(format!("invalid PQ keyfile: {error}")))?;
    let invalid = || CoreError::Keyfile("invalid ML-DSA-44 PQ keyfile".into());
    if keyfile.key_type != "pqMigrationMlDsa44"
        || keyfile.version != 1
        || keyfile.crypto_type != super::CRYPTO_SR25519
    {
        return Err(invalid());
    }
    let address: [u8; 32] = decode_hex_field(&keyfile.account_id)?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    if expected_address.is_some_and(|expected| expected != address) {
        return Err(CoreError::Keyfile(
            "PQ keyfile does not match the requested bound address".into(),
        ));
    }
    let public: [u8; PQ_ML_DSA_44_PUBLIC_KEY_LEN] = decode_hex_field(&keyfile.pq_public_key)?
        .as_slice()
        .try_into()
        .map_err(|_| invalid())?;
    let raw_seed = decode_secret_hex_field(&keyfile.secret_seed)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    if raw_seed.len() != 32 {
        return Err(invalid());
    }
    seed.copy_from_slice(&raw_seed);
    let key = MlDsa44PqMigrationKeypair::from_pq_seed_ref(&seed);
    if key.public != public {
        return Err(CoreError::Keyfile(
            "PQ keyfile public key does not match its secret seed".into(),
        ));
    }
    if let Some(stored) = keyfile.ss58_address.as_deref() {
        if super::public_key_from_ss58(stored)? != address {
            return Err(CoreError::Keyfile("PQ keyfile address mismatch".into()));
        }
    }
    Ok((key, address))
}

#[cfg(all(test, feature = "host"))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keyfiles::{decrypt_keyfile_data, encrypt_keyfile_data};

    const MNEMONIC: &str = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

    #[test]
    fn derivation_matches_pallet_vectors() {
        let mini: [u8; 32] =
            hex::decode("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
                .unwrap()
                .try_into()
                .unwrap();
        assert_eq!(
            derive_pq_seed(&mini).as_slice(),
            hex::decode("4e479e6b37baf3ef10b1aa20a92969d1bbbd7a9f6de022fbbbc1af1a3ae2bdb4")
                .unwrap()
                .as_slice()
        );
        let mnemonic = PqMigrationKeypair::from_mnemonic(MNEMONIC, None).unwrap();
        let direct = PqMigrationKeypair::from_mini_secret(&mini).unwrap();
        assert_eq!(mnemonic.public_key(), direct.public_key());
        assert_eq!(
            derive_pq_seed(&[1; 32]).as_slice(),
            hex::decode("72a36dd3269a2d5ffe33788402856b70f747a7ee15ec22f718d460221e2f9c6b")
                .unwrap()
                .as_slice()
        );
    }

    #[test]
    fn transaction_signs_original_address_and_full_payload() {
        let key = PqMigrationKeypair::from_mini_secret(&[1; 32]).unwrap();
        let payload = vec![7; 1024];
        let signed = key
            .sign_for_address_with_randomness([9; 32], &payload, &[4; 32])
            .unwrap();
        let signer = crate::signers::PqMigrationSigner::new(key, [9; 32]);
        assert_eq!(signed.signer, signer.address());
        assert!(verify_pq_transaction(
            signer.public_key(),
            &payload,
            &signed.sig
        ));
        assert!(!verify_pq_transaction(
            signer.public_key(),
            b"shortened",
            &signed.sig
        ));
        let encoded = codec::Encode::encode(&signed);
        assert_eq!(encoded.len(), 32 + PQ_SIGNATURE_LEN);
        let reference = mldsa::sign_message(
            &derive_pq_seed(&[1; 32]),
            &payload,
            PQ_TRANSACTION_CONTEXT,
            &[4; 32],
        )
        .unwrap();
        assert_eq!(signed.sig, reference);
        let runtime_signature = subtensor_runtime_common::SubtensorSignature::PqMlDsa65 {
            signer: sp_core::crypto::AccountId32::new(signed.signer),
            sig: signed.sig.to_vec().try_into().unwrap(),
        };
        let mut expected = vec![PQ_MIGRATION_SIGNATURE_VERSION];
        expected.extend_from_slice(&signed.signer);
        expected.extend_from_slice(&codec::Encode::encode(&codec::Compact(
            PQ_SIGNATURE_LEN as u32,
        )));
        expected.extend_from_slice(&signed.sig);
        assert_eq!(codec::Encode::encode(&runtime_signature), expected);
    }

    #[test]
    fn ec_binding_matches_pallet_verification() {
        let key = PqMigrationKeypair::from_mini_secret(&[1; 32]).unwrap();
        let signature = sign_ec_binding_with_randomness(&key, [8; 32], [9; 32], &[4; 32]).unwrap();
        let payload = codec::Encode::encode(&(
            sp_core::H256([8; 32]),
            sp_core::crypto::AccountId32::new([9; 32]),
            b"bittensor/pq-bind",
        ));
        assert_eq!(payload.len(), 81);
        let mut expected = [8; 32].to_vec();
        expected.extend_from_slice(&[9; 32]);
        expected.extend_from_slice(b"bittensor/pq-bind");
        assert_eq!(payload, expected);
        assert!(pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            key.public_key(),
            &signature,
            &payload
        ));
        assert!(!pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            key.public_key(),
            &signature,
            b"bittensor/pq-bind".as_slice()
        ));
        assert!(verify_ec_binding(
            key.public_key(),
            [8; 32],
            [9; 32],
            &signature
        ));
        assert!(!verify_ec_binding(
            key.public_key(),
            [8; 32],
            [10; 32],
            &signature
        ));
        assert!(!verify_pq_transaction(
            key.public_key(),
            b"bittensor/pq-bind",
            &signature
        ));
    }

    #[test]
    fn generated_key_produces_pallet_verified_binding() {
        let key = PqMigrationKeypair::generate().unwrap();
        let signature = sign_ec_binding_with_randomness(&key, [8; 32], [9; 32], &[4; 32]).unwrap();
        let payload = codec::Encode::encode(&(
            sp_core::H256([8; 32]),
            sp_core::crypto::AccountId32::new([9; 32]),
            b"bittensor/pq-bind",
        ));
        assert_eq!(payload.len(), 81);
        assert!(pallet_pq_keys::verify_pq_signature(
            pallet_pq_keys::PqScheme::MlDsa65,
            key.public_key(),
            &signature,
            &payload
        ));
    }

    #[test]
    fn slh_abandon_public_key_crosschecks_rustcrypto() {
        use slh_dsa::{signature::Keypair, Shake128s, SigningKey};

        const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        const PUBLIC_KEY: &str = "c65abda19b539de0ce28dfca2e0209e913ee9fc56448f84422d9870c0b5440bb";
        let key = SlhPqMigrationKeypair::from_mnemonic(MNEMONIC, None).unwrap();
        let seed = derive_slh_pq_seed(&mini_secret_from_mnemonic(MNEMONIC, None).unwrap());
        let reference =
            SigningKey::<Shake128s>::slh_keygen_internal(&seed[..16], &seed[16..32], &seed[32..]);
        assert_eq!(
            hex::encode(reference.verifying_key().to_bytes()),
            PUBLIC_KEY
        );
        assert_eq!(hex::encode(key.public_key()), PUBLIC_KEY);
        assert_eq!(PQ_SLH_PUBLIC_KEY_LEN, 32);
        assert_eq!(PQ_SLH_SIGNATURE_LEN, 7856);
    }

    #[test]
    fn slh_binding_transaction_and_keyfile_round_trip() {
        let key = SlhPqMigrationKeypair::from_mini_secret(&[1; 32]);
        let binding = key.sign_ec_binding([8; 32], [9; 32]).unwrap();
        assert!(verify_slh_ec_binding(
            key.public_key(),
            [8; 32],
            [9; 32],
            &binding
        ));
        assert!(!verify_slh_ec_binding(
            key.public_key(),
            [8; 32],
            [10; 32],
            &binding
        ));
        assert!(!verify_slh_pq_transaction(
            key.public_key(),
            b"not a binding",
            &binding
        ));
        let payload = slh_binding_payload([8; 32], [9; 32]);
        assert_eq!(payload.len(), 100);
        assert_eq!(&payload[64..], SLH_BINDING_CONTEXT);

        let signature = key.sign_for_address([9; 32], &[7; 1024]).unwrap();
        assert!(verify_slh_pq_transaction(
            key.public_key(),
            &[7; 1024],
            &signature.sig
        ));
        let signer = crate::signers::SlhPqMigrationSigner::new(key, [9; 32]);
        assert_eq!(signer.address(), signature.signer);

        let key = SlhPqMigrationKeypair::from_mini_secret(&[2; 32]);
        let plain = slh_pq_keyfile_data(&key, [3; 32], 42).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(value["keyType"], "pqMigrationSlhDsaShake128s");
        let encrypted = encrypt_keyfile_data(&plain, "test password").unwrap();
        let decrypted = decrypt_keyfile_data(&encrypted, Some("test password")).unwrap();
        let (restored, address) =
            slh_pq_keypair_from_keyfile_data(&decrypted, Some([3; 32])).unwrap();
        assert_eq!(address, [3; 32]);
        assert_eq!(restored.public_key(), key.public_key());
        assert!(slh_pq_keypair_from_keyfile_data(&decrypted, Some([4; 32])).is_err());
    }

    #[test]
    fn encrypted_pq_keyfile_round_trip() {
        let key = PqMigrationKeypair::from_mini_secret(&[2; 32]).unwrap();
        let plain = pq_keyfile_data(&key, [3; 32], 42).unwrap();
        let public: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(public["cryptoType"], crate::keys::CRYPTO_SR25519);
        let encrypted = encrypt_keyfile_data(&plain, "test password").unwrap();
        let decrypted = decrypt_keyfile_data(&encrypted, Some("test password")).unwrap();
        let (restored, address) = pq_keypair_from_keyfile_data(&decrypted, Some([3; 32])).unwrap();
        assert_eq!(address, [3; 32]);
        assert_eq!(restored.public_key(), key.public_key());
        assert!(pq_keypair_from_keyfile_data(&decrypted, Some([4; 32])).is_err());
    }

    #[test]
    fn equivalent_suri_spellings_derive_identical_pq_and_rotating_seeds() {
        use crate::keys::derive_substrate_suri_hashed_v1_seed;

        for (lhs, rhs, scheme) in [
            ("//1", "//01", 0),
            ("//1", "//01", 1),
            ("/0", "/00", 0),
            ("//01/02//Alice", "//1/2//Alice", 0),
        ] {
            let addr_l = derive_substrate_suri_address(MNEMONIC, None, lhs, scheme).unwrap();
            let addr_r = derive_substrate_suri_address(MNEMONIC, None, rhs, scheme).unwrap();
            assert_eq!(addr_l, addr_r, "addresses must match for {lhs} vs {rhs}");

            let pq_l = derive_substrate_suri_pq_seed(MNEMONIC, None, lhs, scheme).unwrap();
            let pq_r = derive_substrate_suri_pq_seed(MNEMONIC, None, rhs, scheme).unwrap();
            assert_eq!(pq_l.as_slice(), pq_r.as_slice());

            let rot_l = derive_substrate_suri_hashed_v1_seed(MNEMONIC, None, lhs, scheme).unwrap();
            let rot_r = derive_substrate_suri_hashed_v1_seed(MNEMONIC, None, rhs, scheme).unwrap();
            assert_eq!(rot_l.as_slice(), rot_r.as_slice());
        }

        let pq_1 = derive_substrate_suri_pq_seed(MNEMONIC, None, "//1", 0).unwrap();
        let pq_2 = derive_substrate_suri_pq_seed(MNEMONIC, None, "//2", 0).unwrap();
        assert_ne!(pq_1.as_slice(), pq_2.as_slice());
    }

    #[test]
    fn overlong_suri_path_exceeding_guest_limit_is_rejected() {
        use crate::keys::derive_substrate_suri_hashed_v1_seed;

        let ok_path = "//0".repeat(MAX_SURI_JUNCTIONS);
        let too_long = "//0".repeat(MAX_SURI_JUNCTIONS + 1);

        assert!(derive_substrate_suri_address(MNEMONIC, None, &ok_path, 0).is_ok());
        assert!(derive_substrate_suri_pq_seed(MNEMONIC, None, &ok_path, 0).is_ok());
        assert!(derive_substrate_suri_hashed_v1_seed(MNEMONIC, None, &ok_path, 0).is_ok());

        assert!(derive_substrate_suri_address(MNEMONIC, None, &too_long, 0).is_err());
        assert!(derive_substrate_suri_pq_seed(MNEMONIC, None, &too_long, 0).is_err());
        assert!(derive_substrate_suri_hashed_v1_seed(MNEMONIC, None, &too_long, 0).is_err());
    }

    #[test]
    fn verify_hashed_authorization_for_account_accepts_in_place_migrated_wallet() {
        use crate::keys::{
            verify_hashed_authorization, verify_hashed_authorization_for_account, Keypair,
            CRYPTO_HASHED, CRYPTO_HASHED_ED25519, DEFAULT_SS58_FORMAT,
        };

        let permanent = [0x42u8; 32];
        let payload = b"full-extrinsic-payload-for-in-place-migrated-wallet";
        for crypto_type in [CRYPTO_HASHED, CRYPTO_HASHED_ED25519] {
            let kp = Keypair::from_migrated_seed(
                &[0x11u8; 32],
                permanent,
                crypto_type,
                DEFAULT_SS58_FORMAT,
            )
            .unwrap();
            let descriptor = kp.hashed_descriptor().unwrap();
            let commitment = kp.hashed_commitment(0).unwrap();
            let proof = kp.sign_hashed(payload).unwrap();

            assert!(
                !verify_hashed_authorization(&proof, payload, &descriptor, 0, &commitment,)
                    .unwrap()
            );
            assert!(verify_hashed_authorization_for_account(
                &proof,
                payload,
                &descriptor,
                0,
                &commitment,
                Some(permanent),
            )
            .unwrap());
            assert!(!verify_hashed_authorization_for_account(
                &proof,
                payload,
                &descriptor,
                0,
                &commitment,
                Some([0x99u8; 32]),
            )
            .unwrap());
        }
    }
}
