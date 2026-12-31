//! Node-side post-quantum keystore adapter.
//!
//! Consensus key operations are synchronous because Substrate's `Keystore` trait is
//! synchronous. Aura and GRANDPA must invoke them on blocking workers, never inline in
//! their async reactors.

use blake2::{Blake2b, Digest, digest::consts::U32};
use codec::Encode;
use sp_core::crypto::{ByteArray, ExposeSecret, KeyTypeId, Pair as _, SecretUri};
use sp_keystore::{Error, Keystore};
use std::str::FromStr;
use std::sync::Arc;
use subtensor_pq_consensus::{
    AURA_CONTEXT, ConsensusSchemeId, GRANDPA_CONTEXT, POP_CONTEXT, PQ_CRYPTO_ID, PqAuthorityId,
    PqConsensusScheme as _,
    slh_dsa::{self, Pair, Public, Signature},
};
use zeroize::Zeroizing;

type Blake2b256 = Blake2b<U32>;

#[derive(Clone)]
pub struct PqKeystore {
    inner: Arc<sc_keystore::LocalKeystore>,
}

enum PqSigningKey {
    Canonical(Zeroizing<Vec<u8>>),
    LegacySlh(Pair),
}

/// Keep PQ keys in distinct on-disk namespaces: LocalKeystore infers the
/// classical secret algorithm from the conventional AURA/GRAN key type.
const SLH_AURA_KEY_TYPE: KeyTypeId = KeyTypeId(*b"slha");
const SLH_GRANDPA_KEY_TYPE: KeyTypeId = KeyTypeId(*b"slhg");
const ML_AURA_KEY_TYPE: KeyTypeId = KeyTypeId(*b"mlsa");
const ML_GRANDPA_KEY_TYPE: KeyTypeId = KeyTypeId(*b"mlsg");

fn storage_key_type(key_type: KeyTypeId) -> KeyTypeId {
    match key_type {
        sp_application_crypto::key_types::AURA => SLH_AURA_KEY_TYPE,
        sp_application_crypto::key_types::GRANDPA => SLH_GRANDPA_KEY_TYPE,
        _ => key_type,
    }
}

fn ml_storage_key_type(key_type: KeyTypeId) -> Option<KeyTypeId> {
    match key_type {
        sp_application_crypto::key_types::AURA => Some(ML_AURA_KEY_TYPE),
        sp_application_crypto::key_types::GRANDPA => Some(ML_GRANDPA_KEY_TYPE),
        _ => None,
    }
}

/// Recover the raw BIP-39 mini-secret of a mnemonic using Substrate's entropy/PBKDF2 convention.
fn mini_secret_from_phrase(
    phrase: &str,
    password: Option<&str>,
) -> Result<Zeroizing<[u8; 32]>, ()> {
    let mnemonic =
        bip39::Mnemonic::parse_in_normalized(bip39::Language::English, phrase).map_err(|_| ())?;
    let (entropy, len) = mnemonic.to_entropy_array();
    let entropy = Zeroizing::new(entropy);
    let seed = Zeroizing::new(
        substrate_bip39::seed_from_entropy(entropy.get(..len).ok_or(())?, password.unwrap_or(""))
            .map_err(|_| ())?,
    );
    let mini: [u8; 32] = seed
        .get(..32)
        .and_then(|mini| mini.try_into().ok())
        .ok_or(())?;
    Ok(Zeroizing::new(mini))
}

impl PqKeystore {
    pub fn new(inner: Arc<sc_keystore::LocalKeystore>) -> Self {
        Self { inner }
    }

    fn with_password<R>(&self, f: impl FnOnce(Option<&str>) -> R) -> R {
        let password = self.inner.password();
        let password_ref = password.as_ref().map(|p| p.expose_secret().as_str());
        f(password_ref)
    }

    pub(crate) fn derive_pq_secret(
        scheme: ConsensusSchemeId,
        suri: &str,
        password: Option<&str>,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let mini = Self::derive_pq_suri_seed(suri, password)?;
        Ok(Self::scheme_secret(scheme, &mini))
    }

    fn scheme_secret(scheme: ConsensusSchemeId, mini: &[u8; 32]) -> Zeroizing<Vec<u8>> {
        if scheme == ConsensusSchemeId::SlhDsaShake128s {
            let derived = Zeroizing::new(subtensor_pq_consensus::derive_seed(mini));
            Zeroizing::new(derived.to_vec())
        } else {
            Zeroizing::new(mini.to_vec())
        }
    }

    /// Derive the 32-byte PQ consensus seed for a SURI the same way as
    /// `bittensor_core::derive_substrate_suri_pq_seed`: start from the phrase's raw
    /// mini-secret and fold in each junction's hard/soft flag and chain code.
    ///
    /// - Mnemonic and development (`//Alice`) URIs use the BIP-39 mini-secret, with the
    ///   SURI password (or the keystore password override) as the BIP-39 passphrase.
    /// - Raw `0x` hex URIs use the 32 seed bytes directly. Without junctions they are
    ///   used as-is, so stored raw seeds keep their meaning.
    /// - A URI without junctions hashes `mini-secret || "bittensor/ml-dsa-65"`; a URI
    ///   with junctions hashes `"bittensor/pq-suri-seed/v1" || 0 || mini-secret ||
    ///   junction count || (hard flag || chain code)*`.
    pub(crate) fn derive_pq_suri_seed(
        suri: &str,
        password: Option<&str>,
    ) -> Result<Zeroizing<[u8; 32]>, Error> {
        if suri.trim().is_empty() {
            return Err(Error::ValidationError(
                "secret URI cannot be empty; omit seed to generate random keys".into(),
            ));
        }
        let invalid = || Error::ValidationError("invalid PQ secret URI".into());
        let parsed = SecretUri::from_str(suri).map_err(|_| invalid())?;
        let phrase = parsed.phrase.expose_secret();
        let (mini, raw_hex) = if let Some(stripped) = phrase.strip_prefix("0x") {
            if parsed.password.is_some() {
                return Err(Error::ValidationError(
                    "raw hex seed URIs do not support ///password suffixes".into(),
                ));
            }
            let mut seed = Zeroizing::new([0u8; 32]);
            hex::decode_to_slice(stripped, seed.as_mut()).map_err(|_| invalid())?;
            (seed, true)
        } else {
            let pass = password.or_else(|| {
                parsed
                    .password
                    .as_ref()
                    .map(|password| password.expose_secret().as_str())
            });
            (
                mini_secret_from_phrase(phrase, pass).map_err(|_| invalid())?,
                false,
            )
        };
        if parsed.junctions.is_empty() {
            if raw_hex {
                return Ok(mini);
            }
            return Ok(Zeroizing::new(pallet_pq_keys::derive_pq_seed(&mini)));
        }
        let count = u32::try_from(parsed.junctions.len()).map_err(|_| invalid())?;
        let mut hasher = Blake2b256::new();
        hasher.update(b"bittensor/pq-suri-seed/v1");
        hasher.update([0u8]); // classical_scheme = Sr25519
        hasher.update(mini.as_slice());
        hasher.update(count.to_le_bytes());
        for junction in &parsed.junctions {
            hasher.update([u8::from(junction.is_hard())]);
            hasher.update(junction.inner());
        }
        Ok(Zeroizing::new(hasher.finalize().into()))
    }

    /// Resolve a stored SURI to the secret matching `expected_public`. Keys stored
    /// before PQ consensus SURI derivation was aligned with the SDK helper re-derive
    /// through `derive_pq_secret_v1` when the aligned derivation does not match.
    fn derive_stored_pq_secret(
        scheme: ConsensusSchemeId,
        suri: &str,
        password: Option<&str>,
        expected_public: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let matches =
            |secret: &[u8]| scheme.public_from_seed(secret).as_deref() == Some(expected_public);
        let current = Self::derive_pq_secret(scheme, suri, password);
        if current.as_ref().is_ok_and(|secret| matches(secret)) {
            return current;
        }
        match Self::derive_pq_secret_v1(scheme, suri, password) {
            Ok(previous) if matches(&previous) => {
                log::warn!(
                    target: "pq_keystore",
                    "Loading an existing stored PQ consensus key with the legacy SURI format",
                );
                Ok(previous)
            }
            _ => current.and_then(|_| {
                Err(Error::ValidationError(
                    "stored PQ secret does not match public key".into(),
                ))
            }),
        }
    }

    /// Earlier PQ consensus derivation, kept only so previously stored keys keep loading.
    fn derive_pq_secret_v1(
        scheme: ConsensusSchemeId,
        suri: &str,
        password: Option<&str>,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let mini = Self::derive_pq_mini_v1(suri, password)?;
        Ok(Self::scheme_secret(scheme, &mini))
    }

    fn derive_pq_mini_v1(suri: &str, password: Option<&str>) -> Result<Zeroizing<[u8; 32]>, Error> {
        if suri.trim().is_empty() {
            return Err(Error::ValidationError(
                "secret URI cannot be empty; omit seed to generate random keys".into(),
            ));
        }
        let (sr_pair, raw_seed) = sp_core::sr25519::Pair::from_string_with_seed(suri, password)
            .map_err(|_| Error::ValidationError("invalid PQ secret URI".into()))?;
        Ok(match raw_seed {
            Some(seed) => Zeroizing::new(seed),
            None => {
                // Soft derivation junctions return a 64-byte expanded sr25519 secret
                // whose upper 32 nonce bytes are freshly randomized by schnorrkel on
                // every soft step; hash only the deterministic lower 32 bytes with
                // domain separation so soft URIs re-derive identically.
                let raw = Zeroizing::new(sr_pair.to_raw_vec());
                let Some(lower) = raw.get(..32) else {
                    return Err(Error::ValidationError("invalid expanded PQ secret".into()));
                };
                let mut input = Zeroizing::new(Vec::with_capacity(38 + 32));
                input.extend_from_slice(b"bittensor/pq-consensus/soft-secret/v1");
                input.extend_from_slice(lower);
                Zeroizing::new(sp_core::hashing::blake2_256(&input))
            }
        })
    }

    fn insert_secret(&self, key_type: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), Error> {
        self.inner
            .insert_anonymous(key_type, suri, public)
            .map_err(Error::from)
    }

    fn key_phrase_by_type(
        &self,
        public: &[u8],
        key_type: KeyTypeId,
    ) -> Result<Option<Zeroizing<String>>, Error> {
        Ok(self
            .inner
            .key_phrase_by_type(public, key_type)?
            .map(Zeroizing::new))
    }

    #[cfg(test)]
    pub fn inner(&self) -> &Arc<sc_keystore::LocalKeystore> {
        &self.inner
    }

    /// Install a disposable local key only when its public ID occurs in this role's roster.
    pub(crate) fn provision_development_role(
        &self,
        name: &str,
        key_type: KeyTypeId,
        roster: &[PqAuthorityId],
    ) -> Result<(), Error> {
        let role = match key_type {
            sp_application_crypto::key_types::AURA => "aura",
            sp_application_crypto::key_types::GRANDPA => "grandpa",
            _ => {
                return Err(Error::ValidationError(
                    "unsupported development consensus role".into(),
                ));
            }
        };
        let schemes: std::collections::BTreeSet<_> =
            roster.iter().filter_map(PqAuthorityId::scheme).collect();
        for scheme in schemes {
            let suri = crate::pq_author_rpc::derive_role_suri(
                &format!("//{name}"),
                crate::pq_author_rpc::scheme_label(scheme),
                role,
            )
            .map_err(|_| Error::ValidationError("invalid development role URI".into()))?;
            // Genesis uses the fixed development phrase without a password. Store the
            // derived mini-secret as a raw URI so a keystore password cannot alter it.
            let invalid_seed = || Error::ValidationError("invalid development key seed".into());
            let mut candidates =
                vec![Self::derive_pq_suri_seed(&suri, None).map_err(|_| invalid_seed())?];
            // Older exported development chain specs carry the earlier dev roster.
            candidates.push(Self::derive_pq_mini_v1(&suri, None).map_err(|_| invalid_seed())?);
            for seed in candidates {
                let secret = Self::scheme_secret(scheme, &seed);
                let public = scheme
                    .public_from_seed(&secret)
                    .and_then(|key| PqAuthorityId::new(scheme, key))
                    .ok_or_else(|| {
                        Error::ValidationError("invalid development public key".into())
                    })?;
                if roster.contains(&public) {
                    if self.pq_signing_key(key_type, &public)?.is_none() {
                        let storage_type = ml_storage_key_type(key_type).ok_or_else(|| {
                            Error::ValidationError("unsupported development key namespace".into())
                        })?;
                        let raw = Zeroizing::new(format!("0x{}", hex::encode(*seed)));
                        self.insert_secret(storage_type, &raw, &public.encode())?;
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    fn ensure_suri_respects_password(suri: &str, password: Option<&str>) -> Result<(), Error> {
        let parsed = SecretUri::from_str(suri)
            .map_err(|_| Error::ValidationError("invalid PQ secret URI".into()))?;
        let phrase = parsed.phrase.expose_secret();
        if phrase.starts_with("0x") || phrase.starts_with("0X") {
            if password.is_some() {
                return Err(Error::ValidationError(
                    "raw hex seed URIs cannot be imported when a keystore password is configured; \
                     use a BIP-39 mnemonic phrase or omit the seed to generate password-protected keys"
                        .into(),
                ));
            }
            if parsed.password.is_some() {
                return Err(Error::ValidationError(
                    "raw hex seed URIs do not support ///password suffixes".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn generate_ml(
        &self,
        key_type: KeyTypeId,
        scheme: ConsensusSchemeId,
        seed: Option<&str>,
    ) -> Result<PqAuthorityId, Error> {
        let ml_type = ml_storage_key_type(key_type)
            .ok_or_else(|| Error::ValidationError("invalid PQ key type".into()))?;
        let (suri, secret) = self.with_password(
            |password| -> Result<(Zeroizing<String>, Zeroizing<Vec<u8>>), Error> {
                let suri = match seed {
                    Some(seed) => {
                        if seed.trim().is_empty() {
                            return Err(Error::ValidationError(
                                "secret URI cannot be empty; omit seed to generate random keys"
                                    .into(),
                            ));
                        }
                        Self::ensure_suri_respects_password(seed, password)?;
                        Zeroizing::new(seed.to_owned())
                    }
                    None => {
                        Zeroizing::new(sp_core::sr25519::Pair::generate_with_phrase(password).1)
                    }
                };
                let secret = Self::derive_pq_secret(scheme, &suri, password)?;
                Ok((suri, secret))
            },
        )?;
        let public = scheme
            .public_from_seed(&secret)
            .ok_or_else(|| Error::ValidationError("invalid PQ secret".into()))?;
        let public = PqAuthorityId::new(scheme, public)
            .ok_or_else(|| Error::ValidationError("PQ public key length mismatch".into()))?;
        self.insert_secret(ml_type, &suri, &public.encode())?;
        Ok(public)
    }

    fn pq_signing_key(
        &self,
        id: KeyTypeId,
        authority: &PqAuthorityId,
    ) -> Result<Option<PqSigningKey>, Error> {
        let Some(scheme) = authority.scheme() else {
            return Ok(None);
        };
        let Some(key_type) = ml_storage_key_type(id) else {
            return Ok(None);
        };
        if let Some(suri) = self.key_phrase_by_type(&authority.encode(), key_type)? {
            log::debug!(
                target: "pq_keystore",
                "Found PQ secret for {:?} scheme {:?}; deriving signer",
                id,
                scheme,
            );
            let secret = self.with_password(|password| {
                Self::derive_stored_pq_secret(scheme, &suri, password, authority.raw_public_bytes())
            })?;
            return Ok(Some(PqSigningKey::Canonical(secret)));
        }

        // Backwards-compatible lookup for legacy 32-byte SLH keys stored under slha/slhg.
        if scheme == ConsensusSchemeId::SlhDsaShake128s
            && let Some(suri) =
                self.key_phrase_by_type(authority.raw_public_bytes(), storage_key_type(id))?
        {
            let pair = self.with_password(|password| {
                Pair::from_string(&suri, password)
                    .map_err(|_| Error::ValidationError("invalid stored SLH secret URI".into()))
            })?;
            if pair.public().as_ref() != authority.raw_public_bytes() {
                return Err(Error::ValidationError(
                    "stored SLH secret does not match public key".into(),
                ));
            }
            return Ok(Some(PqSigningKey::LegacySlh(pair)));
        }

        Ok(None)
    }

    fn sign_ml(
        &self,
        id: KeyTypeId,
        authority: &PqAuthorityId,
        msg: &[u8],
        context: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let Some(scheme) = authority.scheme() else {
            return Ok(None);
        };
        Ok(match self.pq_signing_key(id, authority)? {
            Some(PqSigningKey::Canonical(secret)) => scheme.sign(&secret, msg, context, None),
            Some(PqSigningKey::LegacySlh(pair)) => {
                Some(pair.sign_with_context(msg, context).as_ref().to_vec())
            }
            None => None,
        })
    }

    pub fn ml_proof_of_possession(
        &self,
        key_type: KeyTypeId,
        public: &PqAuthorityId,
        account_encoded: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let message =
            subtensor_pq_consensus::pop_message(account_encoded, public.raw_public_bytes());
        self.sign_ml(
            key_type,
            public,
            &message,
            subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
        )
    }

    pub fn insert(&self, key_type: KeyTypeId, suri: &str, public: &Public) -> Result<(), Error> {
        let pair = self.with_password(|password| {
            Self::ensure_suri_respects_password(suri, password)?;
            Pair::from_string(suri, password)
                .map_err(|_| Error::ValidationError("invalid SLH secret URI".into()))
        })?;
        if pair.public() != *public {
            return Err(Error::ValidationError(
                "SLH public key does not match secret URI".into(),
            ));
        }
        self.insert_secret(storage_key_type(key_type), suri, public.as_ref())
    }

    #[allow(dead_code)]
    pub fn generate_new(&self, key_type: KeyTypeId, seed: Option<&str>) -> Result<Public, Error> {
        let (pair, phrase) = self.with_password(|password| match seed {
            Some(seed) => {
                Self::ensure_suri_respects_password(seed, password)?;
                Pair::from_string(seed, password)
                    .map(|pair| (pair, Zeroizing::new(seed.to_owned())))
                    .map_err(|_| Error::ValidationError("invalid SLH secret URI".into()))
            }
            None => {
                let (pair, phrase, _) = Pair::generate_with_phrase(password);
                Ok((pair, Zeroizing::new(phrase)))
            }
        })?;
        let public = pair.public();
        self.insert_secret(storage_key_type(key_type), &phrase, public.as_ref())?;
        Ok(public)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn public_keys(&self, key_type: KeyTypeId) -> Vec<Public> {
        self.inner
            .keys(storage_key_type(key_type))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|public| Public::from_slice(&public).ok())
            .collect()
    }

    #[cfg(test)]
    pub fn sign(
        &self,
        key_type: KeyTypeId,
        public: &Public,
        message: &[u8],
    ) -> Result<Option<Signature>, Error> {
        use codec::Decode;
        self.sign_with(key_type, slh_dsa::CRYPTO_ID, public.as_ref(), message)
            .map(|signature| {
                signature.and_then(|bytes| Signature::decode(&mut bytes.as_slice()).ok())
            })
    }

    #[allow(dead_code)]
    pub fn proof_of_possession(
        &self,
        key_type: KeyTypeId,
        public: &Public,
    ) -> Result<Option<Signature>, Error> {
        let Some(suri) = self.key_phrase_by_type(public.as_ref(), storage_key_type(key_type))?
        else {
            return Ok(None);
        };
        let pair = self.with_password(|password| {
            Pair::from_string(&suri, password)
                .map_err(|_| Error::ValidationError("invalid stored SLH secret URI".into()))
        })?;
        if pair.public() != *public {
            return Err(Error::ValidationError(
                "stored SLH secret does not match public key".into(),
            ));
        }
        let statement =
            <Pair as sp_core::proof_of_possession::NonAggregatable>::proof_of_possession_statement(
                public,
            );
        let signature = Some(pair.sign_with_context(&statement, POP_CONTEXT));
        Ok(signature.filter(|signature| {
            subtensor_pq_consensus::SlhDsaShake128s::verify(
                public.as_ref(),
                &statement,
                POP_CONTEXT,
                signature.as_ref(),
            )
        }))
    }
}

impl Keystore for PqKeystore {
    fn sign_with(
        &self,
        id: KeyTypeId,
        crypto_id: sp_core::crypto::CryptoTypeId,
        public: &[u8],
        msg: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        if crypto_id == PQ_CRYPTO_ID {
            let authority = PqAuthorityId::from_raw_vec(public)
                .filter(|authority| authority.scheme().is_some())
                .ok_or_else(|| {
                    Error::ValidationError("invalid scheme-tagged PQ public key".into())
                })?;
            let context = match id {
                sp_application_crypto::key_types::AURA => AURA_CONTEXT,
                sp_application_crypto::key_types::GRANDPA => GRANDPA_CONTEXT,
                _ => return Ok(None),
            };
            return self.sign_ml(id, &authority, msg, context);
        }
        if crypto_id != slh_dsa::CRYPTO_ID {
            return self.inner.sign_with(id, crypto_id, public, msg);
        }
        let public = Public::from_slice(public)
            .map_err(|()| Error::ValidationError("invalid SLH public key length".into()))?;
        let Some(suri) = self.key_phrase_by_type(public.as_ref(), storage_key_type(id))? else {
            return Ok(None);
        };
        let pair = self.with_password(|password| {
            Pair::from_string(&suri, password)
                .map_err(|_| Error::ValidationError("invalid stored SLH secret URI".into()))
        })?;
        if pair.public() != public {
            return Err(Error::ValidationError(
                "stored SLH secret does not match public key".into(),
            ));
        }
        Ok(Some(
            pair.sign_with_context(
                msg,
                match id {
                    sp_application_crypto::key_types::AURA => AURA_CONTEXT,
                    sp_application_crypto::key_types::GRANDPA => GRANDPA_CONTEXT,
                    _ => &[],
                },
            )
            .encode(),
        ))
    }

    fn keys(&self, key_type: KeyTypeId) -> Result<Vec<Vec<u8>>, Error> {
        let mut keys = self.inner.keys(key_type)?;
        let slh_type = storage_key_type(key_type);
        if slh_type != key_type {
            keys.extend(self.inner.keys(slh_type)?);
        }
        if let Some(ml_type) = ml_storage_key_type(key_type)
            && let Ok(ml) = self.inner.keys(ml_type)
        {
            keys.extend(ml.into_iter().filter_map(|key| {
                PqAuthorityId::from_raw_vec(&key)
                    .filter(|id| id.scheme().is_some())
                    .map(|id| id.raw_public_bytes().to_vec())
            }));
        }
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
        if public_keys.is_empty() {
            return false;
        }
        public_keys.iter().all(|(public, key_type)| {
            use sp_application_crypto::key_types::{AURA, GRANDPA};
            let consensus_type = match *key_type {
                AURA | ML_AURA_KEY_TYPE => AURA,
                GRANDPA | ML_GRANDPA_KEY_TYPE => GRANDPA,
                _ => return self.inner.has_keys(&[(public.clone(), *key_type)]),
            };
            let available = |id: &PqAuthorityId| {
                self.pq_signing_key(consensus_type, id)
                    .is_ok_and(|key| key.is_some())
            };
            if let Some(authority) = PqAuthorityId::from_raw_vec(public) {
                return match authority {
                    PqAuthorityId::Legacy(bytes) => {
                        *key_type == consensus_type
                            && self.inner.has_keys(&[(bytes.to_vec(), consensus_type)])
                    }
                    authority => available(&authority),
                };
            }

            // Older RPC clients supply raw keys. An untagged 32-byte key may
            // belong to either the classical or the dedicated SLH namespace.
            if public.len() == 32 {
                if *key_type == consensus_type
                    && self.inner.has_keys(&[(public.clone(), consensus_type)])
                {
                    return true;
                }
                return PqAuthorityId::new(ConsensusSchemeId::SlhDsaShake128s, public.clone())
                    .is_some_and(|key| available(&key));
            }
            [
                ConsensusSchemeId::MlDsa44,
                ConsensusSchemeId::MlDsa65,
                ConsensusSchemeId::MlDsa87,
            ]
            .into_iter()
            .find(|scheme| scheme.public_len() == public.len())
            .and_then(|scheme| PqAuthorityId::new(scheme, public.clone()))
            .is_some_and(|key| available(&key))
        })
    }

    fn insert(&self, key_type: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), ()> {
        match key_type {
            SLH_AURA_KEY_TYPE | SLH_GRANDPA_KEY_TYPE => {
                let public = Public::from_slice(public).map_err(|_| ())?;
                let key_type = if key_type == SLH_AURA_KEY_TYPE {
                    sp_application_crypto::key_types::AURA
                } else {
                    sp_application_crypto::key_types::GRANDPA
                };
                self.insert(key_type, suri, &public).map_err(|_| ())
            }
            ML_AURA_KEY_TYPE | ML_GRANDPA_KEY_TYPE => {
                let authority = PqAuthorityId::from_raw_vec(public).ok_or(())?;
                let scheme = authority.scheme().ok_or(())?;
                let secret = self
                    .with_password(|password| {
                        Self::ensure_suri_respects_password(suri, password)?;
                        Self::derive_pq_secret(scheme, suri, password)
                    })
                    .map_err(|_| ())?;
                if scheme.public_from_seed(&secret).as_deref() != Some(authority.raw_public_bytes())
                {
                    return Err(());
                }
                self.insert_secret(key_type, suri, &authority.encode())
                    .map_err(|_| ())
            }
            // Preserve author_insertKey's classical aura/gran behavior. Only explicit
            // slha/slhg and mlsa/mlsg namespaces opt into PQ secret parsing.
            _ => self.insert_secret(key_type, suri, public).map_err(|_| ()),
        }
    }

    fn sr25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::sr25519::Public> {
        self.inner.sr25519_public_keys(key_type)
    }
    fn sr25519_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::sr25519::Public, Error> {
        self.inner.sr25519_generate_new(key_type, seed)
    }
    fn sr25519_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::sr25519::Signature>, Error> {
        self.inner.sr25519_sign(key_type, public, msg)
    }
    fn sr25519_vrf_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        data: &sp_core::sr25519::vrf::VrfSignData,
    ) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, Error> {
        self.inner.sr25519_vrf_sign(key_type, public, data)
    }
    fn sr25519_vrf_pre_output(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::sr25519::Public,
        input: &sp_core::sr25519::vrf::VrfInput,
    ) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, Error> {
        self.inner.sr25519_vrf_pre_output(key_type, public, input)
    }
    fn ed25519_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ed25519::Public> {
        self.inner.ed25519_public_keys(key_type)
    }
    fn ed25519_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ed25519::Public, Error> {
        self.inner.ed25519_generate_new(key_type, seed)
    }
    fn ed25519_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::ed25519::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ed25519::Signature>, Error> {
        self.inner.ed25519_sign(key_type, public, msg)
    }
    fn ecdsa_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
        self.inner.ecdsa_public_keys(key_type)
    }
    fn ecdsa_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ecdsa::Public, Error> {
        self.inner.ecdsa_generate_new(key_type, seed)
    }
    fn ecdsa_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::ecdsa::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ecdsa::Signature>, Error> {
        self.inner.ecdsa_sign(key_type, public, msg)
    }
    fn ecdsa_sign_prehashed(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::ecdsa::Public,
        msg: &[u8; 32],
    ) -> Result<Option<sp_core::ecdsa::Signature>, Error> {
        self.inner.ecdsa_sign_prehashed(key_type, public, msg)
    }
    #[cfg(feature = "bandersnatch-experimental")]
    fn bandersnatch_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::bandersnatch::Public> {
        self.inner.bandersnatch_public_keys(key_type)
    }
    #[cfg(feature = "bandersnatch-experimental")]
    fn bandersnatch_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::bandersnatch::Public, Error> {
        self.inner.bandersnatch_generate_new(key_type, seed)
    }
    #[cfg(feature = "bandersnatch-experimental")]
    fn bandersnatch_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::bandersnatch::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::bandersnatch::Signature>, Error> {
        self.inner.bandersnatch_sign(key_type, public, msg)
    }
    #[cfg(feature = "bandersnatch-experimental")]
    fn bandersnatch_vrf_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::bandersnatch::Public,
        input: &sp_core::bandersnatch::vrf::VrfSignData,
    ) -> Result<Option<sp_core::bandersnatch::vrf::VrfSignature>, Error> {
        self.inner.bandersnatch_vrf_sign(key_type, public, input)
    }
    #[cfg(feature = "bandersnatch-experimental")]
    fn bandersnatch_vrf_pre_output(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::bandersnatch::Public,
        input: &sp_core::bandersnatch::vrf::VrfInput,
    ) -> Result<Option<sp_core::bandersnatch::vrf::VrfPreOutput>, Error> {
        self.inner
            .bandersnatch_vrf_pre_output(key_type, public, input)
    }
    #[cfg(feature = "bandersnatch-experimental")]
    fn bandersnatch_ring_vrf_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::bandersnatch::Public,
        input: &sp_core::bandersnatch::vrf::VrfInput,
        prover: &sp_core::bandersnatch::ring_vrf::RingProver,
    ) -> Result<Option<sp_core::bandersnatch::ring_vrf::RingVrfSignature>, Error> {
        self.inner
            .bandersnatch_ring_vrf_sign(key_type, public, input, prover)
    }
    #[cfg(feature = "bls-experimental")]
    fn bls381_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::bls381::Public> {
        self.inner.bls381_public_keys(key_type)
    }
    #[cfg(feature = "bls-experimental")]
    fn ecdsa_bls381_public_keys(&self, key_type: KeyTypeId) -> Vec<sp_core::ecdsa_bls381::Public> {
        self.inner.ecdsa_bls381_public_keys(key_type)
    }
    #[cfg(feature = "bls-experimental")]
    fn bls381_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::bls381::Public, Error> {
        self.inner.bls381_generate_new(key_type, seed)
    }
    #[cfg(feature = "bls-experimental")]
    fn ecdsa_bls381_generate_new(
        &self,
        key_type: KeyTypeId,
        seed: Option<&str>,
    ) -> Result<sp_core::ecdsa_bls381::Public, Error> {
        self.inner.ecdsa_bls381_generate_new(key_type, seed)
    }
    #[cfg(feature = "bls-experimental")]
    fn bls381_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::bls381::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::bls381::Signature>, Error> {
        self.inner.bls381_sign(key_type, public, msg)
    }
    #[cfg(feature = "bls-experimental")]
    fn bls381_generate_proof_of_possession(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::bls381::Public,
    ) -> Result<Option<sp_core::bls381::Signature>, Error> {
        self.inner
            .bls381_generate_proof_of_possession(key_type, public)
    }
    #[cfg(feature = "bls-experimental")]
    fn ecdsa_bls381_sign(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::ecdsa_bls381::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ecdsa_bls381::Signature>, Error> {
        self.inner.ecdsa_bls381_sign(key_type, public, msg)
    }
    #[cfg(feature = "bls-experimental")]
    fn ecdsa_bls381_sign_with_keccak256(
        &self,
        key_type: KeyTypeId,
        public: &sp_core::ecdsa_bls381::Public,
        msg: &[u8],
    ) -> Result<Option<sp_core::ecdsa_bls381::Signature>, Error> {
        self.inner
            .ecdsa_bls381_sign_with_keccak256(key_type, public, msg)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use sc_consensus_aura::{AuraConsensusPair, AuraScheme, PqAuraPair};
    use sc_keystore::LocalKeystore;
    use sp_consensus_aura::Slot;
    use sp_core::crypto::SecretString;
    const AURA: KeyTypeId = sp_application_crypto::key_types::AURA;
    const GRANDPA: KeyTypeId = sp_application_crypto::key_types::GRANDPA;

    const ALL_PQ_SCHEMES: [ConsensusSchemeId; 4] = [
        ConsensusSchemeId::SlhDsaShake128s,
        ConsensusSchemeId::MlDsa44,
        ConsensusSchemeId::MlDsa65,
        ConsensusSchemeId::MlDsa87,
    ];

    #[test]
    fn empty_named_validator_keystore_provisions_only_its_active_roles()
    -> Result<(), Box<dyn std::error::Error>> {
        for scheme in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::SlhDsaShake128s,
        ] {
            let (author, voter) = crate::chain_spec::pq_authority_keys_from_seed("One", scheme);
            let (other_author, other_voter) =
                crate::chain_spec::pq_authority_keys_from_seed("Two", scheme);
            let dir = tempfile::tempdir()?;
            let password = Some(SecretString::from("development-keystore".to_owned()));
            let open = || {
                LocalKeystore::open(dir.path(), password.clone())
                    .map(|inner| PqKeystore::new(Arc::new(inner)))
            };
            let store = open()?;
            let keys = [(author.encode(), AURA), (voter.encode(), GRANDPA)];
            assert!(!store.has_keys(&keys));
            let authors = [author.clone(), other_author.clone()];
            let voters = [voter.clone(), other_voter.clone()];
            store.provision_development_role("One", AURA, &authors)?;
            store.provision_development_role("One", GRANDPA, &voters)?;
            drop(store);
            let store = open()?;
            store.provision_development_role("One", AURA, &authors)?;
            store.provision_development_role("One", GRANDPA, &voters)?;
            assert!(store.has_keys(&keys));
            for (key, role, context) in [
                (author, AURA, AURA_CONTEXT),
                (voter, GRANDPA, GRANDPA_CONTEXT),
            ] {
                let signature = store
                    .sign_with(role, PQ_CRYPTO_ID, &key.encode(), b"fresh validator")?
                    .ok_or("missing consensus signing key")?;
                assert!(scheme.verify(key.as_ref(), b"fresh validator", context, &signature));
            }
            assert!(!store.has_keys(&[(other_author.encode(), AURA)]));
            assert!(!store.has_keys(&[(other_voter.encode(), GRANDPA)]));
        }
        Ok(())
    }

    fn pair(n: u8) -> (Pair, String) {
        let pair = Pair::from_seed_slice(&subtensor_pq_consensus::derive_seed(&[n; 32])).unwrap();
        let suri = format!("0x{}", hex::encode(pair.to_raw_vec()));
        (pair, suri)
    }

    #[test]
    fn separates_slh_storage_and_consensus_signing_contexts() {
        let inner = Arc::new(LocalKeystore::in_memory());
        let store = PqKeystore::new(inner.clone());
        let (aura_pair, aura_suri) = pair(1);
        let (grandpa_pair, grandpa_suri) = pair(2);
        store.insert(AURA, &aura_suri, &aura_pair.public()).unwrap();
        store
            .insert(GRANDPA, &grandpa_suri, &grandpa_pair.public())
            .unwrap();

        assert!(
            inner
                .keys(SLH_AURA_KEY_TYPE)
                .unwrap()
                .contains(&aura_pair.public().to_raw_vec())
        );
        assert!(
            inner
                .keys(SLH_GRANDPA_KEY_TYPE)
                .unwrap()
                .contains(&grandpa_pair.public().to_raw_vec())
        );
        assert!(
            !inner
                .keys(AURA)
                .unwrap()
                .contains(&aura_pair.public().to_raw_vec())
        );
        assert!(store.has_keys(&[(aura_pair.public().to_raw_vec(), AURA)]));

        let (slh_pair, slh_suri) = pair(3);
        Keystore::insert(
            &store,
            SLH_AURA_KEY_TYPE,
            &slh_suri,
            slh_pair.public().as_ref(),
        )
        .unwrap();
        assert!(inner.has_keys(&[(slh_pair.public().to_raw_vec(), SLH_AURA_KEY_TYPE)]));

        let aura_signature = store
            .sign(AURA, &aura_pair.public(), b"message")
            .unwrap()
            .unwrap();
        assert!(subtensor_pq_consensus::SlhDsaShake128s::verify(
            aura_pair.public().as_ref(),
            b"message",
            AURA_CONTEXT,
            aura_signature.as_ref(),
        ));
        assert!(!subtensor_pq_consensus::SlhDsaShake128s::verify(
            aura_pair.public().as_ref(),
            b"message",
            GRANDPA_CONTEXT,
            aura_signature.as_ref(),
        ));
        let grandpa_signature = store
            .sign(GRANDPA, &grandpa_pair.public(), b"message")
            .unwrap()
            .unwrap();
        assert!(subtensor_pq_consensus::SlhDsaShake128s::verify(
            grandpa_pair.public().as_ref(),
            b"message",
            GRANDPA_CONTEXT,
            grandpa_signature.as_ref(),
        ));
    }

    #[test]
    fn disk_backed_pq_keys_support_all_four_schemes_and_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        for (index, scheme) in ALL_PQ_SCHEMES.into_iter().enumerate() {
            let suri = format!("//Disk//{index}");
            let (aura, grandpa) = {
                let store = PqKeystore::new(Arc::new(LocalKeystore::open(
                    temp_dir.path().join(index.to_string()),
                    None,
                )?));
                (
                    store.generate_ml(AURA, scheme, Some(&suri))?,
                    store.generate_ml(GRANDPA, scheme, Some(&suri))?,
                )
            };
            let store = PqKeystore::new(Arc::new(LocalKeystore::open(
                temp_dir.path().join(index.to_string()),
                None,
            )?));
            let ml_type = KeyTypeId(*b"mlsa");
            assert_eq!(store.inner().keys(ml_type)?, vec![aura.encode()]);
            assert_eq!(store.keys(AURA)?, vec![aura.as_ref().to_vec()]);
            let account = [7u8; 32];
            let pop = store
                .ml_proof_of_possession(AURA, &aura, &account)?
                .ok_or("disk-backed PQ key missing after restart")?;
            let pop_msg = subtensor_pq_consensus::pop_message(&account, aura.as_ref());
            assert!(scheme.verify(
                aura.as_ref(),
                &pop_msg,
                subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
                &pop
            ));
            for (key_type, authority, context) in [
                (AURA, aura, AURA_CONTEXT),
                (GRANDPA, grandpa, GRANDPA_CONTEXT),
            ] {
                assert!(store.has_keys(&[(authority.to_raw_vec(), key_type)]));
                let signature = store
                    .sign_with(key_type, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"vote")?
                    .ok_or("disk-backed PQ vote secret missing after restart")?;
                assert_eq!(signature.len(), scheme.signature_len());
                assert!(scheme.verify(authority.as_ref(), b"vote", context, &signature));
            }
        }
        Ok(())
    }

    #[test]
    fn pq_keys_support_all_four_schemes_and_explicit_insertion() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        for (index, scheme) in ALL_PQ_SCHEMES.into_iter().enumerate() {
            let suri = format!("0x{}", hex::encode([index as u8 + 1; 32]));
            let authority = store.generate_ml(AURA, scheme, Some(&suri)).unwrap();
            assert!(store.has_keys(&[(authority.to_raw_vec(), AURA)]));
            assert!(store.has_keys(&[(authority.as_ref().to_vec(), AURA)]));
            assert!(
                store
                    .keys(AURA)
                    .unwrap()
                    .contains(&authority.as_ref().to_vec())
            );
            let signature = store
                .sign_with(AURA, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"message")
                .unwrap()
                .unwrap();
            assert_eq!(signature.len(), scheme.signature_len());
            assert!(scheme.verify(authority.as_ref(), b"message", AURA_CONTEXT, &signature));
            assert!(!scheme.verify(authority.as_ref(), b"message", GRANDPA_CONTEXT, &signature));
            let account = [9u8; 32];
            let pop = store
                .ml_proof_of_possession(AURA, &authority, &account)
                .unwrap()
                .unwrap();
            let pop_msg = subtensor_pq_consensus::pop_message(&account, authority.as_ref());
            assert!(scheme.verify(
                authority.as_ref(),
                &pop_msg,
                subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
                &pop
            ));

            let inserted = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
            Keystore::insert(&inserted, ML_AURA_KEY_TYPE, &suri, &authority.to_raw_vec()).unwrap();
            assert!(inserted.has_keys(&[(authority.to_raw_vec(), AURA)]));
            assert!(inserted.has_keys(&[(authority.as_ref().to_vec(), ML_AURA_KEY_TYPE)]));
            assert!(inserted.has_keys(&[(authority.to_raw_vec(), ML_AURA_KEY_TYPE)]));
            assert!(!inserted.has_keys(&[(authority.to_raw_vec(), ML_GRANDPA_KEY_TYPE)]));
            assert_eq!(
                inserted
                    .sign_with(AURA, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"message")
                    .unwrap()
                    .unwrap(),
                signature,
            );
        }
    }

    #[test]
    fn slh_dsa_end_to_end_aura_and_grandpa_signing_and_verification() {
        let store = Arc::new(PqKeystore::new(Arc::new(LocalKeystore::in_memory())));
        let keystore: sp_keystore::KeystorePtr = store.clone();
        let aura = store
            .generate_ml(
                AURA,
                ConsensusSchemeId::SlhDsaShake128s,
                Some("//Slh//aura"),
            )
            .unwrap();
        let grandpa = store
            .generate_ml(
                GRANDPA,
                ConsensusSchemeId::SlhDsaShake128s,
                Some("//Slh//grandpa"),
            )
            .unwrap();

        // Aura claim_slot + seal + verify with PQ_CRYPTO_ID (#8).
        let scheme = PqAuraPair::scheme(&aura, Some(Slot::from(10)), Slot::from(10)).unwrap();
        assert_eq!(scheme, AuraScheme::Pq(ConsensusSchemeId::SlhDsaShake128s));
        let claimed = PqAuraPair::claim_slot(
            Slot::from(10),
            scheme,
            std::slice::from_ref(&aura),
            &keystore,
        );
        assert_eq!(claimed.as_ref(), Some(&aura));
        let seal = PqAuraPair::seal(b"header-hash", scheme, &aura, &keystore).unwrap();
        assert!(PqAuraPair::verify_scheme(
            &seal,
            scheme,
            b"header-hash",
            &aura
        ));
        assert!(!PqAuraPair::verify_scheme(
            &seal,
            scheme,
            b"other-hash",
            &aura
        ));

        // GRANDPA sign_message_with_activation + verify_signature with PQ_CRYPTO_ID (#8).
        let msg =
            sp_consensus_grandpa::Message::<node_subtensor_runtime::opaque::Header>::Precommit(
                sp_consensus_grandpa::Precommit::<node_subtensor_runtime::opaque::Header> {
                    target_hash: sp_core::H256::repeat_byte(0xab),
                    target_number: 42u32,
                },
            );
        let signed = sp_consensus_grandpa::sign_message_with_activation(
            keystore,
            msg.clone(),
            grandpa.clone(),
            1,
            5,
            Some(5),
        )
        .expect("SLH GRANDPA signing must succeed");
        assert!(
            sp_consensus_grandpa::check_message_signature_with_activation(
                &signed.message,
                &signed.id,
                &signed.signature,
                1,
                5,
                Some(5),
            )
        );
        assert!(
            !sp_consensus_grandpa::check_message_signature_with_activation(
                &signed.message,
                &signed.id,
                &signed.signature,
                2,
                5,
                Some(5),
            )
        );
    }

    #[test]
    fn disk_backed_pq_keystore_respects_password_and_rejects_wrong_password()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let dir = temp_dir.path().join("pw");
        let correct_pw = Some(SecretString::from("validator-secret-pw".to_owned()));
        let wrong_pw = Some(SecretString::from("wrong-password".to_owned()));

        // Generate a random mnemonic key with keystore password configured (#9).
        let authority = {
            let store = PqKeystore::new(Arc::new(LocalKeystore::open(&dir, correct_pw.clone())?));
            let key = store.generate_ml(AURA, ConsensusSchemeId::MlDsa44, None)?;
            let sig = store
                .sign_with(AURA, PQ_CRYPTO_ID, &key.to_raw_vec(), b"msg")?
                .ok_or("missing key with correct password")?;
            assert!(ConsensusSchemeId::MlDsa44.verify(key.as_ref(), b"msg", AURA_CONTEXT, &sig));
            key
        };

        // Reopening with the same password signs cleanly.
        {
            let store = PqKeystore::new(Arc::new(LocalKeystore::open(&dir, correct_pw)?));
            let sig = store
                .sign_with(AURA, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"msg")?
                .ok_or("missing key after reopen with correct password")?;
            assert!(ConsensusSchemeId::MlDsa44.verify(
                authority.as_ref(),
                b"msg",
                AURA_CONTEXT,
                &sig
            ));
        }

        // Reopening without password or with wrong password must fail with public-key mismatch (#9).
        for bad_pw in [None, wrong_pw] {
            let store = PqKeystore::new(Arc::new(LocalKeystore::open(&dir, bad_pw)?));
            assert!(
                store
                    .sign_with(AURA, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"msg")
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn tagged_pq_key_in_classical_namespace_is_unavailable() {
        let inner = Arc::new(LocalKeystore::in_memory());
        let store = PqKeystore::new(inner.clone());
        let authority = store
            .generate_ml(AURA, ConsensusSchemeId::MlDsa44, Some("//Alice"))
            .unwrap();
        let encoded = authority.to_raw_vec();
        Keystore::insert(&*inner, GRANDPA, "//Alice", &encoded).unwrap();
        assert!(!store.has_keys(&[(encoded.clone(), GRANDPA)]));
        Keystore::insert(&*inner, ML_GRANDPA_KEY_TYPE, "//Bob", &encoded).unwrap();
        assert!(!store.has_keys(&[(encoded, GRANDPA)]));
    }

    #[test]
    fn has_keys_returns_false_for_empty_list() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        assert!(!store.has_keys(&[]));
    }

    #[test]
    fn deleting_disk_key_file_immediately_revokes_pq_key() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp_dir = tempfile::tempdir()?;
        let dir = temp_dir.path().join("revoke");
        let store = PqKeystore::new(Arc::new(LocalKeystore::open(&dir, None)?));
        let authority = store.generate_ml(AURA, ConsensusSchemeId::MlDsa44, Some("//Revoke"))?;
        assert!(store.has_keys(&[(authority.to_raw_vec(), AURA)]));
        assert!(store.keys(AURA)?.contains(&authority.as_ref().to_vec()));
        assert!(
            store
                .sign_with(AURA, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"block")?
                .is_some()
        );

        // Remove all key files from the keystore directory on disk (#107).
        for entry in std::fs::read_dir(&dir)? {
            std::fs::remove_file(entry?.path())?;
        }

        // Revocation must take effect immediately without restarting the process.
        assert!(!store.has_keys(&[(authority.to_raw_vec(), AURA)]));
        assert!(!store.has_keys(&[(authority.as_ref().to_vec(), AURA)]));
        assert!(store.keys(AURA)?.is_empty());
        assert!(
            store
                .sign_with(AURA, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"block")?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn insert_ml_rejects_trailing_bytes_and_keys_are_deduplicated() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        let suri = "//Canonical//test";
        let authority = store
            .generate_ml(AURA, ConsensusSchemeId::MlDsa44, Some(suri))
            .unwrap();
        let mut with_trailing = authority.to_raw_vec();
        with_trailing.push(0x99);

        // Trailing bytes must be rejected strictly (#108).
        let fresh = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        assert!(Keystore::insert(&fresh, ML_AURA_KEY_TYPE, suri, &with_trailing).is_err());
        assert!(!fresh.has_keys(&[(authority.to_raw_vec(), AURA)]));
        assert!(fresh.keys(AURA).unwrap().is_empty());

        // Inserting canonical bytes twice yields a single deduplicated entry in keys().
        Keystore::insert(&fresh, ML_AURA_KEY_TYPE, suri, &authority.to_raw_vec()).unwrap();
        Keystore::insert(&fresh, ML_AURA_KEY_TYPE, suri, &authority.to_raw_vec()).unwrap();
        assert_eq!(fresh.keys(AURA).unwrap(), vec![authority.as_ref().to_vec()]);
    }

    #[test]
    fn rejects_a_public_secret_mismatch() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        let (expected, _) = pair(3);
        let (_, other_suri) = pair(4);
        assert!(store.insert(AURA, &other_suri, &expected.public()).is_err());
        assert!(!store.has_keys(&[(expected.public().to_raw_vec(), AURA)]));
    }

    #[test]
    fn classical_keys_still_use_the_original_storage_type() {
        let inner = Arc::new(LocalKeystore::in_memory());
        let store = PqKeystore::new(inner.clone());
        let classical = sp_core::sr25519::Pair::from_string("//Alice", None).unwrap();
        Keystore::insert(&store, AURA, "//Alice", classical.public().as_ref()).unwrap();
        assert!(inner.has_keys(&[(classical.public().to_raw_vec(), AURA)]));
        assert!(!inner.has_keys(&[(classical.public().to_raw_vec(), SLH_AURA_KEY_TYPE)]));
        let signature = store
            .sr25519_sign(AURA, &classical.public(), b"classical")
            .unwrap()
            .unwrap();
        assert!(sp_core::sr25519::Pair::verify(
            &signature,
            b"classical",
            &classical.public()
        ));
    }

    #[test]
    fn legacy_generic_signing_delegates_to_the_classical_keystore() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        let pair = sp_core::ed25519::Pair::from_string("//Alice", None).unwrap();
        Keystore::insert(&store, GRANDPA, "//Alice", pair.public().as_ref()).unwrap();
        let signature = store
            .sign_with(
                GRANDPA,
                sp_core::ed25519::CRYPTO_ID,
                pair.public().as_ref(),
                b"legacy vote",
            )
            .unwrap()
            .unwrap();
        let signature = sp_core::ed25519::Signature::try_from(signature.as_slice()).unwrap();
        assert!(sp_core::ed25519::Pair::verify(
            &signature,
            b"legacy vote",
            &pair.public(),
        ));
    }

    #[test]
    fn aura_scheme_enforces_activation_boundaries_for_legacy_and_all_pq_schemes() {
        let legacy = PqAuthorityId::from([7; 32]);
        for (from_slot, slot) in [(None, 0), (Some(100), 10)] {
            assert_eq!(
                PqAuraPair::scheme(&legacy, from_slot.map(Slot::from), slot.into()),
                Some(AuraScheme::Legacy)
            );
        }
        // Once slot >= from_slot, legacy keys are rejected (#2).
        for slot in [100, 101] {
            assert_eq!(
                PqAuraPair::scheme(&legacy, Some(Slot::from(100)), slot.into()),
                None
            );
        }

        for scheme in ALL_PQ_SCHEMES {
            let public = PqAuthorityId::new(scheme, vec![scheme as u8; scheme.public_len()])
                .expect("test authority has the scheme's exact public-key length");
            // PQ authorities are rejected before activation and active at or after from_slot.
            for (from_slot, slot) in [(None, 10), (Some(100), 10), (Some(100), 99)] {
                assert_eq!(
                    PqAuraPair::scheme(&public, from_slot.map(Slot::from), slot.into()),
                    None
                );
            }
            for slot in [100, 101] {
                assert_eq!(
                    PqAuraPair::scheme(&public, Some(Slot::from(100)), slot.into()),
                    Some(AuraScheme::Pq(scheme))
                );
            }
        }
    }

    #[test]
    fn proof_of_possession_is_in_the_pop_context() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        let (pair, suri) = pair(5);
        store.insert(GRANDPA, &suri, &pair.public()).unwrap();
        let pop = store
            .proof_of_possession(GRANDPA, &pair.public())
            .unwrap()
            .unwrap();
        let statement =
            <Pair as sp_core::proof_of_possession::NonAggregatable>::proof_of_possession_statement(
                &pair.public(),
            );
        assert!(subtensor_pq_consensus::SlhDsaShake128s::verify(
            pair.public().as_ref(),
            &statement,
            POP_CONTEXT,
            pop.as_ref(),
        ));
        assert!(!subtensor_pq_consensus::SlhDsaShake128s::verify(
            pair.public().as_ref(),
            &statement,
            GRANDPA_CONTEXT,
            pop.as_ref(),
        ));
    }

    #[test]
    fn empty_suri_is_rejected_while_omitted_suri_generates_random_keys() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        for blank in ["", "   ", "\t\n"] {
            assert!(
                store
                    .generate_ml(AURA, ConsensusSchemeId::MlDsa44, Some(blank))
                    .is_err()
            );
            assert!(PqKeystore::derive_pq_secret(ConsensusSchemeId::MlDsa44, blank, None).is_err());
        }
        let first = store
            .generate_ml(AURA, ConsensusSchemeId::MlDsa44, None)
            .unwrap();
        let second = store
            .generate_ml(AURA, ConsensusSchemeId::MlDsa44, None)
            .unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn soft_junction_suri_derives_valid_pq_keys_for_all_schemes() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        let suri = "bottom drive obey lake curtain smoke basket hold race lonely fit walk/soft/0";
        for scheme in ALL_PQ_SCHEMES {
            let aura = store.generate_ml(AURA, scheme, Some(suri)).unwrap();
            assert_eq!(aura.scheme(), Some(scheme));
            let sig = store
                .sign_with(AURA, PQ_CRYPTO_ID, &aura.to_raw_vec(), b"soft-seal")
                .unwrap()
                .unwrap();
            assert!(scheme.verify(aura.as_ref(), b"soft-seal", AURA_CONTEXT, &sig));
            // Deterministic across re-derivation.
            let again = store.generate_ml(AURA, scheme, Some(suri)).unwrap();
            assert_eq!(aura, again);
        }
    }

    #[test]
    fn raw_hex_seed_imports_are_rejected_on_password_protected_keystore()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let password = Some(SecretString::from("validator-keystore-pass".to_owned()));
        let store = PqKeystore::new(Arc::new(LocalKeystore::open(dir.path(), password.clone())?));
        let raw_seed = format!("0x{}", hex::encode([0x42u8; 32]));
        let raw_seed_with_path = format!("{raw_seed}//ml-dsa-44//aura");

        for scheme in ALL_PQ_SCHEMES {
            for candidate in [&raw_seed, &raw_seed_with_path] {
                let err = store
                    .generate_ml(AURA, scheme, Some(candidate))
                    .expect_err("raw hex seed must be rejected when keystore password is set");
                assert!(
                    err.to_string().contains("keystore password"),
                    "unexpected error for {scheme:?}: {err}"
                );
            }
        }
        // Keystore::insert (ML and SLH) and legacy generate_new must also reject raw seeds.
        let secret = PqKeystore::derive_pq_secret(ConsensusSchemeId::MlDsa44, &raw_seed, None)?;
        let ml_pub = PqAuthorityId::new(
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa44
                .public_from_seed(&secret)
                .unwrap(),
        )
        .unwrap();
        assert!(Keystore::insert(&store, ML_AURA_KEY_TYPE, &raw_seed, &ml_pub.encode()).is_err());
        let slh_raw_seed = format!("0x{}", hex::encode([0x42u8; 48]));
        let slh_pair = Pair::from_string(&slh_raw_seed, None).unwrap();
        assert!(
            store
                .insert(AURA, &slh_raw_seed, &slh_pair.public())
                .is_err()
        );
        assert!(store.generate_new(AURA, Some(&slh_raw_seed)).is_err());
        // No files should have been persisted to disk.
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);

        // Mnemonic import and random generation succeed and actually require the password to sign.
        let mnemonic = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
        let imported = store.generate_ml(AURA, ConsensusSchemeId::MlDsa44, Some(mnemonic))?;
        let random_key = store.generate_ml(GRANDPA, ConsensusSchemeId::MlDsa44, None)?;
        assert!(store.has_keys(&[(imported.encode(), AURA), (random_key.encode(), GRANDPA)]));

        // Reopening the same directory without the password must NOT be able to sign.
        let passwordless = PqKeystore::new(Arc::new(LocalKeystore::open(dir.path(), None)?));
        assert!(
            passwordless
                .sign_with(AURA, PQ_CRYPTO_ID, &imported.to_raw_vec(), b"seal")
                .is_err()
        );
        assert!(
            passwordless
                .sign_with(GRANDPA, PQ_CRYPTO_ID, &random_key.to_raw_vec(), b"vote")
                .is_err()
        );

        // Passwordless keystore still permits explicit raw-seed imports without ///password.
        let open_dir = tempfile::tempdir()?;
        let open_store = PqKeystore::new(Arc::new(LocalKeystore::open(open_dir.path(), None)?));
        let open_key = open_store.generate_ml(AURA, ConsensusSchemeId::MlDsa44, Some(&raw_seed))?;
        assert_eq!(open_key, ml_pub);
        Ok(())
    }

    const TEST_MNEMONIC: &str =
        "bottom drive obey lake curtain smoke basket hold race lonely fit walk";

    fn suri_seed(suri: &str, password: Option<&str>) -> [u8; 32] {
        *PqKeystore::derive_pq_suri_seed(suri, password).unwrap()
    }

    /// Golden vectors produced by `bittensor_core::derive_substrate_suri_pq_seed`
    /// for the test mnemonic (which is also the Substrate dev phrase), scheme 0.
    fn golden(hex_seed: &str) -> [u8; 32] {
        hex::decode(hex_seed).unwrap().try_into().unwrap()
    }

    #[test]
    fn suri_seed_matches_sdk_helper_golden_vectors() {
        for (suri, password, expected) in [
            (
                TEST_MNEMONIC.to_string(),
                None,
                "4e479e6b37baf3ef10b1aa20a92969d1bbbd7a9f6de022fbbbc1af1a3ae2bdb4",
            ),
            (
                format!("{TEST_MNEMONIC}///my-pass"),
                None,
                "864fb7d37509616c59ea4e37692516197d64d4e9ca9faf7b8151547766c18713",
            ),
            (
                TEST_MNEMONIC.to_string(),
                Some("my-pass"),
                "864fb7d37509616c59ea4e37692516197d64d4e9ca9faf7b8151547766c18713",
            ),
            (
                format!("{TEST_MNEMONIC}//ml-dsa-44//aura"),
                None,
                "870b1a0a9a1ffee4ead2ed3d3667b06513aa4d565f5ff133cb60bb77c327d2d3",
            ),
            (
                format!("{TEST_MNEMONIC}/soft/1//ml-dsa-44//grandpa///my-pass"),
                None,
                "5bccac9e10a9bb3479e75ad7b477b1e87f1d6162b0f78a878bca089c6bee5e02",
            ),
            (
                format!("{TEST_MNEMONIC}//01"),
                None,
                "7ff41fd7b0face4563275706bdf5461605cb198af07c218900d670dbbfbfc53e",
            ),
            (
                format!("{TEST_MNEMONIC}//1"),
                None,
                "7ff41fd7b0face4563275706bdf5461605cb198af07c218900d670dbbfbfc53e",
            ),
            (
                format!("{TEST_MNEMONIC}/1"),
                None,
                "127727de437926b29b7f623d0299e8de14eebb7fcac02257ca6b7f4d826ea1f4",
            ),
            (
                format!("{TEST_MNEMONIC}//2"),
                None,
                "6f2c29a442f2bdba09f42aa4ca26be0acae5a08964653f8269686ad1bd872240",
            ),
            (
                "//Alice".to_string(),
                None,
                "cd75635ce32cb5f2feb524f194af26f242192bedf9ac06816a6d200e431adf4d",
            ),
            (
                "//Alice//aura".to_string(),
                None,
                "886cd63d1c69d0d9d35095cc7aa633816a210ba9c6fc3e60951f35915b307a57",
            ),
            (
                "//Bob".to_string(),
                None,
                "cfa1ecde3514cf2402deb0c81fd3a9c32322e360c19df97e4da557df2a960d23",
            ),
            (
                "//Alice//ml-dsa-44//aura".to_string(),
                None,
                "69e48219bb650a20203fbb858dff6946f53f092e290a05515ac4a8e6680bcdc6",
            ),
        ] {
            assert_eq!(suri_seed(&suri, password), golden(expected), "{suri}");
        }
    }

    #[test]
    fn suri_seed_is_deterministic_and_separates_schemes_and_roles() {
        let role = |label: &str, role: &str| {
            crate::pq_author_rpc::derive_role_suri(TEST_MNEMONIC, label, role)
                .unwrap()
                .to_string()
        };
        let mut seeds = std::collections::BTreeSet::new();
        for label in ["ml-dsa-44", "ml-dsa-65", "ml-dsa-87", "slh-dsa-shake-128s"] {
            for r in ["aura", "grandpa"] {
                let suri = role(label, r);
                let first = suri_seed(&suri, None);
                assert_eq!(first, suri_seed(&suri, None));
                assert!(seeds.insert(first), "duplicate seed for {label}/{r}");
            }
        }
        assert_eq!(seeds.len(), 8);
        for scheme in ALL_PQ_SCHEMES {
            let aura = PqKeystore::derive_pq_secret(scheme, &role("ml-dsa-44", "aura"), None);
            let again = PqKeystore::derive_pq_secret(scheme, &role("ml-dsa-44", "aura"), None);
            assert_eq!(aura.unwrap(), again.unwrap());
        }
    }

    #[test]
    fn suri_seed_handles_hard_soft_password_dev_and_hex_uris() {
        let base = suri_seed(TEST_MNEMONIC, None);
        let hard = suri_seed(&format!("{TEST_MNEMONIC}//1"), None);
        let soft = suri_seed(&format!("{TEST_MNEMONIC}/1"), None);
        let hard_two = suri_seed(&format!("{TEST_MNEMONIC}//2"), None);
        let with_pass = suri_seed(&format!("{TEST_MNEMONIC}///my-pass"), None);
        let distinct = [base, hard, soft, hard_two, with_pass];
        let unique: std::collections::BTreeSet<_> = distinct.iter().collect();
        assert_eq!(unique.len(), distinct.len());
        // `//01` and `//1` are the same junction.
        assert_eq!(hard, suri_seed(&format!("{TEST_MNEMONIC}//01"), None));
        // An empty `///` password matches no password.
        assert_eq!(base, suri_seed(&format!("{TEST_MNEMONIC}///"), None));

        // Development URIs use the dev phrase plus the junction.
        let dev = sp_core::crypto::DEV_PHRASE;
        assert_eq!(
            suri_seed("//Alice", None),
            suri_seed(&format!("{dev}//Alice"), None)
        );
        assert_ne!(suri_seed("//Alice", None), suri_seed("//Bob", None));
        assert_eq!(
            suri_seed("//Alice//aura", None),
            golden("886cd63d1c69d0d9d35095cc7aa633816a210ba9c6fc3e60951f35915b307a57")
        );

        // Raw hex seeds are used directly without junctions and fold junctions in otherwise.
        let hex_seed = format!("0x{}", hex::encode([0x42u8; 32]));
        assert_eq!(suri_seed(&hex_seed, None), [0x42u8; 32]);
        let hex_hard = suri_seed(&format!("{hex_seed}//ml-dsa-44//aura"), None);
        let hex_soft = suri_seed(&format!("{hex_seed}/ml-dsa-44/aura"), None);
        assert_ne!(hex_hard, [0x42u8; 32]);
        assert_ne!(hex_hard, hex_soft);
        assert_eq!(
            hex_hard,
            suri_seed(&format!("{hex_seed}//ml-dsa-44//aura"), None)
        );

        // Invalid inputs are rejected.
        for bad in ["not a mnemonic", "0x1234", "0xzz"] {
            assert!(PqKeystore::derive_pq_suri_seed(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn previously_stored_suri_keys_keep_loading_and_signing()
    -> Result<(), Box<dyn std::error::Error>> {
        let hex_seed = format!("0x{}", hex::encode([0x42u8; 32]));
        for scheme in ALL_PQ_SCHEMES {
            for suri in [
                format!("{TEST_MNEMONIC}//ml-dsa-44//aura"),
                format!("{TEST_MNEMONIC}/soft/0//ml-dsa-44//grandpa"),
                format!("{TEST_MNEMONIC}//ml-dsa-65//aura///my-pass"),
                format!("{hex_seed}//ml-dsa-44//aura"),
                "//Alice//ml-dsa-44//aura".to_string(),
            ] {
                let previous = PqKeystore::derive_pq_secret_v1(scheme, &suri, None)?;
                let current = PqKeystore::derive_pq_secret(scheme, &suri, None)?;
                assert_ne!(previous, current, "{suri}");
                let public =
                    PqAuthorityId::new(scheme, scheme.public_from_seed(&previous).unwrap())
                        .unwrap();

                let inner = Arc::new(LocalKeystore::in_memory());
                let store = PqKeystore::new(inner.clone());
                store.insert_secret(ML_AURA_KEY_TYPE, &suri, &public.encode())?;
                assert!(store.has_keys(&[(public.to_raw_vec(), AURA)]), "{suri}");
                let signature = store
                    .sign_with(AURA, PQ_CRYPTO_ID, &public.to_raw_vec(), b"stored")?
                    .ok_or("previously stored PQ key did not sign")?;
                assert!(scheme.verify(public.as_ref(), b"stored", AURA_CONTEXT, &signature));

                // Fresh insertion of the earlier public key is rejected.
                let fresh_store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
                assert!(
                    Keystore::insert(&fresh_store, ML_AURA_KEY_TYPE, &suri, &public.encode())
                        .is_err(),
                    "{suri}"
                );
                assert!(fresh_store.inner().keys(ML_AURA_KEY_TYPE)?.is_empty());

                // Newly generated keys from the same SURI use the aligned derivation.
                let fresh = PqKeystore::new(Arc::new(LocalKeystore::in_memory())).generate_ml(
                    AURA,
                    scheme,
                    Some(&suri),
                )?;
                assert_eq!(
                    fresh.raw_public_bytes(),
                    scheme.public_from_seed(&current).unwrap().as_slice()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn previously_stored_grandpa_and_bare_mnemonic_keys_keep_loading_and_signing()
    -> Result<(), Box<dyn std::error::Error>> {
        for scheme in ALL_PQ_SCHEMES {
            for suri in [
                TEST_MNEMONIC.to_string(),
                format!("{TEST_MNEMONIC}///my-pass"),
                format!("{TEST_MNEMONIC}//ml-dsa-44//grandpa"),
                format!("{TEST_MNEMONIC}/soft/0"),
            ] {
                let previous = PqKeystore::derive_pq_secret_v1(scheme, &suri, None)?;
                let public =
                    PqAuthorityId::new(scheme, scheme.public_from_seed(&previous).unwrap())
                        .unwrap();
                let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
                store.insert_secret(ML_GRANDPA_KEY_TYPE, &suri, &public.encode())?;
                assert!(store.has_keys(&[(public.to_raw_vec(), GRANDPA)]), "{suri}");
                let signature = store
                    .sign_with(GRANDPA, PQ_CRYPTO_ID, &public.to_raw_vec(), b"stored")?
                    .ok_or("previously stored PQ key did not sign")?;
                assert!(scheme.verify(public.as_ref(), b"stored", GRANDPA_CONTEXT, &signature));
                assert!(
                    Keystore::insert(&store, ML_GRANDPA_KEY_TYPE, &suri, &public.encode()).is_err(),
                    "{suri}"
                );
                assert!(store.has_keys(&[(public.to_raw_vec(), GRANDPA)]), "{suri}");
            }
        }
        Ok(())
    }

    #[test]
    fn development_provisioning_accepts_the_earlier_dev_roster()
    -> Result<(), Box<dyn std::error::Error>> {
        for scheme in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::SlhDsaShake128s,
        ] {
            let role_suri = crate::pq_author_rpc::derive_role_suri(
                "//One",
                crate::pq_author_rpc::scheme_label(scheme),
                "aura",
            )?;
            let earlier = PqKeystore::derive_pq_secret_v1(scheme, &role_suri, None)?;
            let earlier =
                PqAuthorityId::new(scheme, scheme.public_from_seed(&earlier).unwrap()).unwrap();
            let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
            store.provision_development_role("One", AURA, std::slice::from_ref(&earlier))?;
            let signature = store
                .sign_with(AURA, PQ_CRYPTO_ID, &earlier.to_raw_vec(), b"dev")?
                .ok_or("earlier development key not provisioned")?;
            assert!(scheme.verify(earlier.as_ref(), b"dev", AURA_CONTEXT, &signature));
        }
        Ok(())
    }
}
