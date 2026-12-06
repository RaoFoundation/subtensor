//! Node-side SLH keystore adapter.
//!
//! Consensus key operations are synchronous because Substrate's `Keystore` trait is
//! synchronous. Aura and GRANDPA must invoke them on blocking workers, never inline in
//! their async reactors.

use codec::{Decode, Encode};
use sp_core::crypto::{ByteArray, KeyTypeId, Pair as _};
use sp_keystore::{Error, Keystore};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use subtensor_pq_consensus::{
    AURA_CONTEXT, ConsensusSchemeId, GRANDPA_CONTEXT, POP_CONTEXT, PQ_CRYPTO_ID, PqAuthorityId,
    PqConsensusScheme as _,
    slh_dsa::{self, Pair, Public, Signature},
};

#[derive(Clone, Default)]
struct SecretIndex(Arc<Mutex<HashMap<(KeyTypeId, Vec<u8>), String>>>);

impl SecretIndex {
    fn insert(&self, key_type: KeyTypeId, public: &[u8], suri: &str) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((key_type, public.to_vec()), suri.to_owned());
    }

    fn get(&self, public: &[u8], key_type: KeyTypeId) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(key_type, public.to_vec()))
            .cloned()
    }

    fn keys(&self, key_type: KeyTypeId) -> Vec<Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .keys()
            .filter(|(stored_type, _)| *stored_type == key_type)
            .map(|(_, public)| public.clone())
            .collect()
    }
}

#[derive(Clone)]
pub struct PqKeystore {
    inner: Arc<sc_keystore::LocalKeystore>,
    secrets: SecretIndex,
}

/// Keep SLH keys in distinct on-disk namespaces: LocalKeystore infers the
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

impl PqKeystore {
    pub fn new(inner: Arc<sc_keystore::LocalKeystore>) -> Self {
        Self {
            inner,
            secrets: SecretIndex::default(),
        }
    }

    fn insert_secret(&self, key_type: KeyTypeId, suri: &str, public: &[u8]) -> Result<(), Error> {
        self.inner
            .insert_anonymous(key_type, suri, public)
            .map_err(Error::from)?;
        // The vendored LocalKeystore retains anonymous in-memory entries as
        // well as disk-backed entries, matching its typed insertion behavior.
        self.secrets.insert(key_type, public, suri);
        Ok(())
    }

    fn key_phrase_by_type(
        &self,
        public: &[u8],
        key_type: KeyTypeId,
    ) -> Result<Option<String>, Error> {
        if let Some(suri) = self.secrets.get(public, key_type) {
            return Ok(Some(suri));
        }
        Ok(self.inner.key_phrase_by_type(public, key_type)?)
    }

    #[cfg(test)]
    pub fn inner(&self) -> &Arc<sc_keystore::LocalKeystore> {
        &self.inner
    }

    pub fn generate_ml(
        &self,
        key_type: KeyTypeId,
        scheme: ConsensusSchemeId,
        seed: Option<&str>,
    ) -> Result<PqAuthorityId, Error> {
        let suri = match seed {
            Some(seed) => seed.to_owned(),
            None => sp_core::sr25519::Pair::generate_with_phrase(None).1,
        };
        let (sr_pair, raw_seed) = sp_core::sr25519::Pair::from_string_with_seed(&suri, None)
            .map_err(|error| Error::ValidationError(format!("invalid ML secret URI: {error:?}")))?;
        let secret = raw_seed.map_or_else(|| sr_pair.to_raw_vec(), |seed| seed.to_vec());
        let seed;
        let secret = if scheme == ConsensusSchemeId::SlhDsaShake128s {
            seed = subtensor_pq_consensus::derive_seed(
                &<[u8; 32]>::try_from(secret.as_slice())
                    .map_err(|_| Error::ValidationError("invalid SLH seed".into()))?,
            );
            seed.as_slice()
        } else {
            secret.as_slice()
        };
        let public = scheme
            .public_from_seed(secret)
            .ok_or_else(|| Error::ValidationError("invalid ML secret".into()))?;
        let public = PqAuthorityId::new(scheme, public)
            .ok_or_else(|| Error::ValidationError("ML public key length mismatch".into()))?;
        let key_type = match key_type {
            sp_application_crypto::key_types::AURA => ML_AURA_KEY_TYPE,
            sp_application_crypto::key_types::GRANDPA => ML_GRANDPA_KEY_TYPE,
            _ => return Err(Error::ValidationError("invalid ML key type".into())),
        };
        self.insert_secret(key_type, &suri, &public.encode())?;
        Ok(public)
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
        let key_type = match id {
            sp_application_crypto::key_types::AURA => ML_AURA_KEY_TYPE,
            sp_application_crypto::key_types::GRANDPA => ML_GRANDPA_KEY_TYPE,
            _ => return Ok(None),
        };
        let Some(suri) = self.key_phrase_by_type(&authority.encode(), key_type)? else {
            return Ok(None);
        };
        log::debug!(
            target: "pq_keystore",
            "Found ML secret for {:?} scheme {:?}; deriving signer",
            id,
            scheme,
        );
        let (sr_pair, raw_seed) = sp_core::sr25519::Pair::from_string_with_seed(&suri, None)
            .map_err(|error| Error::ValidationError(format!("invalid ML secret URI: {error:?}")))?;
        let secret = raw_seed.map_or_else(|| sr_pair.to_raw_vec(), |seed| seed.to_vec());
        let seed;
        let secret = if scheme == ConsensusSchemeId::SlhDsaShake128s {
            seed = subtensor_pq_consensus::derive_seed(
                &<[u8; 32]>::try_from(secret.as_slice())
                    .map_err(|_| Error::ValidationError("invalid SLH seed".into()))?,
            );
            seed.as_slice()
        } else {
            secret.as_slice()
        };
        if scheme.public_from_seed(secret).as_deref() != Some(authority.as_ref()) {
            return Err(Error::ValidationError(
                "stored ML secret does not match public key".into(),
            ));
        }
        Ok(scheme.sign(secret, msg, context, None))
    }

    pub fn ml_proof_of_possession(
        &self,
        key_type: KeyTypeId,
        public: &PqAuthorityId,
    ) -> Result<Option<Vec<u8>>, Error> {
        self.sign_ml(key_type, public, public.as_ref(), POP_CONTEXT)
    }

    pub fn insert(&self, key_type: KeyTypeId, suri: &str, public: &Public) -> Result<(), Error> {
        let pair = Pair::from_string(suri, None).map_err(|error| {
            Error::ValidationError(format!("invalid SLH secret URI: {error:?}"))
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
        let (pair, phrase) = match seed {
            Some(seed) => (
                Pair::from_string(seed, None).map_err(|error| {
                    Error::ValidationError(format!("invalid SLH secret URI: {error:?}"))
                })?,
                seed.to_owned(),
            ),
            None => {
                let (pair, phrase, _) = Pair::generate_with_phrase(None);
                (pair, phrase)
            }
        };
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
        let pair = Pair::from_string(&suri, None).map_err(|error| {
            Error::ValidationError(format!("invalid stored SLH secret URI: {error:?}"))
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
                    Error::ValidationError("invalid scheme-tagged ML public key".into())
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
        let pair = Pair::from_string(&suri, None).map_err(|error| {
            Error::ValidationError(format!("invalid stored SLH secret URI: {error:?}"))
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
        let mut keys = self.secrets.keys(key_type);
        keys.extend(self.secrets.keys(storage_key_type(key_type)));
        keys.extend(self.inner.keys(key_type)?);
        keys.extend(self.inner.keys(storage_key_type(key_type))?);
        if let Ok(mut ml) = self.inner.keys(match key_type {
            sp_application_crypto::key_types::AURA => ML_AURA_KEY_TYPE,
            sp_application_crypto::key_types::GRANDPA => ML_GRANDPA_KEY_TYPE,
            _ => {
                keys.extend(self.secrets.keys(key_type));
                keys.sort();
                keys.dedup();
                return Ok(keys);
            }
        }) {
            let ml_type = match key_type {
                sp_application_crypto::key_types::AURA => ML_AURA_KEY_TYPE,
                sp_application_crypto::key_types::GRANDPA => ML_GRANDPA_KEY_TYPE,
                _ => unreachable!(),
            };
            ml.extend(self.secrets.keys(ml_type));
            keys.extend(ml.drain(..).filter_map(|key| {
                PqAuthorityId::decode(&mut key.as_slice())
                    .ok()
                    .map(|id| id.as_ref().to_vec())
            }));
        }
        Ok(keys)
    }

    fn has_keys(&self, public_keys: &[(Vec<u8>, KeyTypeId)]) -> bool {
        public_keys.iter().all(|(public, key_type)| {
            let ml_type = match *key_type {
                sp_application_crypto::key_types::AURA => ML_AURA_KEY_TYPE,
                sp_application_crypto::key_types::GRANDPA => ML_GRANDPA_KEY_TYPE,
                ML_AURA_KEY_TYPE | ML_GRANDPA_KEY_TYPE => *key_type,
                _ => {
                    return self.secrets.get(public, *key_type).is_some()
                        || self.inner.has_keys(&[(public.clone(), *key_type)]);
                }
            };
            let encoded = PqAuthorityId::from_raw_vec(public)
                .filter(|key| key.scheme().is_some())
                .map(|key| key.encode());
            self.secrets.get(public, *key_type).is_some()
                || self
                    .secrets
                    .get(public, storage_key_type(*key_type))
                    .is_some()
                || self.secrets.get(public, ml_type).is_some()
                || encoded.as_ref().is_some_and(|key| {
                    self.secrets.get(key, ml_type).is_some()
                        || self.inner.has_keys(&[(key.clone(), ml_type)])
                })
                || self.inner.has_keys(&[(public.clone(), *key_type)])
                || self
                    .inner
                    .has_keys(&[(public.clone(), storage_key_type(*key_type))])
                || self.inner.keys(ml_type).is_ok_and(|keys| {
                    keys.into_iter().any(|stored| {
                        PqAuthorityId::from_raw_vec(&stored)
                            .is_some_and(|key| key.scheme().is_some() && key.as_ref() == public)
                    })
                })
                || self.secrets.keys(ml_type).into_iter().any(|stored| {
                    PqAuthorityId::from_raw_vec(&stored)
                        .is_some_and(|key| key.scheme().is_some() && key.as_ref() == public)
                })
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
                let authority = PqAuthorityId::decode(&mut &public[..]).map_err(|_| ())?;
                let scheme = authority
                    .scheme()
                    .filter(|scheme| *scheme != ConsensusSchemeId::SlhDsaShake128s)
                    .ok_or(())?;
                let (sr_pair, raw_seed) =
                    sp_core::sr25519::Pair::from_string_with_seed(suri, None).map_err(|_| ())?;
                let seed = raw_seed.map_or_else(|| sr_pair.to_raw_vec(), |seed| seed.to_vec());
                if scheme.public_from_seed(&seed).as_deref() != Some(authority.as_ref()) {
                    return Err(());
                }
                self.insert_secret(key_type, suri, public).map_err(|_| ())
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
    const AURA: KeyTypeId = sp_application_crypto::key_types::AURA;
    const GRANDPA: KeyTypeId = sp_application_crypto::key_types::GRANDPA;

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
    fn disk_backed_ml_keys_support_all_schemes_and_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        for (index, scheme) in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa65,
            ConsensusSchemeId::MlDsa87,
        ]
        .into_iter()
        .enumerate()
        {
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
            let pop = store
                .ml_proof_of_possession(AURA, &aura)?
                .ok_or("disk-backed ML key missing after restart")?;
            assert!(scheme.verify(aura.as_ref(), aura.as_ref(), POP_CONTEXT, &pop));
            for (key_type, authority, context) in [
                (AURA, aura, AURA_CONTEXT),
                (GRANDPA, grandpa, GRANDPA_CONTEXT),
            ] {
                assert!(store.has_keys(&[(authority.to_raw_vec(), key_type)]));
                let signature = store
                    .sign_with(key_type, PQ_CRYPTO_ID, &authority.to_raw_vec(), b"vote")?
                    .ok_or("disk-backed ML vote secret missing after restart")?;
                assert_eq!(signature.len(), scheme.signature_len());
                assert!(scheme.verify(authority.as_ref(), b"vote", context, &signature));
            }
        }
        Ok(())
    }

    #[test]
    fn ml_keys_support_all_schemes_and_explicit_insertion() {
        let store = PqKeystore::new(Arc::new(LocalKeystore::in_memory()));
        for (index, scheme) in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa65,
            ConsensusSchemeId::MlDsa87,
        ]
        .into_iter()
        .enumerate()
        {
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
            let pop = store
                .ml_proof_of_possession(AURA, &authority)
                .unwrap()
                .unwrap();
            assert!(scheme.verify(authority.as_ref(), authority.as_ref(), POP_CONTEXT, &pop));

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
    fn aura_scheme_follows_installed_authorities_across_activation_boundaries() {
        let legacy = PqAuthorityId::from([7; 32]);
        for (from_slot, slot) in [(None, 0), (Some(100), 10)] {
            assert_eq!(
                PqAuraPair::scheme(&legacy, from_slot.map(Slot::from), slot.into()),
                AuraScheme::Legacy
            );
        }

        for scheme in [
            ConsensusSchemeId::MlDsa44,
            ConsensusSchemeId::MlDsa65,
            ConsensusSchemeId::MlDsa87,
        ] {
            let public = PqAuthorityId::new(scheme, vec![scheme as u8; scheme.public_len()])
                .expect("test authority has the scheme's exact public-key length");
            // An installed PQ set signs immediately, including slots before the
            // legacy-era boundary retained from the first activation.
            for (from_slot, slot) in [(None, 10), (Some(100), 10), (Some(100), 100)] {
                assert_eq!(
                    PqAuraPair::scheme(&public, from_slot.map(Slot::from), slot.into()),
                    AuraScheme::Pq(scheme)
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
}
