//! Portable WASM bindings for PQ migration wallets, P-384 rolling keys, SLH-DSA, ML-DSA-44,
//! and BIP39/BIP32 seed derivation.

use bittensor_core::keys::{
    self, mini_secret_from_mnemonic as core_mini_secret_from_mnemonic,
    MlDsa44PqMigrationKeypair as CoreMlDsa44PqMigrationKeypair,
    PqMigrationKeypair as CorePqMigrationKeypair,
    SlhPqMigrationKeypair as CoreSlhPqMigrationKeypair,
};
use bittensor_core::signers::{
    MlDsa44PqMigrationSigner as CoreMlDsa44PqMigrationSigner,
    PqMigrationSigner as CorePqMigrationSigner, SlhPqMigrationSigner as CoreSlhPqMigrationSigner,
};
use wasm_bindgen::prelude::*;

use crate::errors::{to_js_err, value_err};

fn array<const N: usize>(name: &str, bytes: &[u8]) -> Result<[u8; N], JsValue> {
    bytes
        .try_into()
        .map_err(|_| value_err(format!("{name} must be {N} bytes")))
}

fn address(bytes: &[u8]) -> Result<[u8; 32], JsValue> {
    array("address", bytes)
}

fn commitment32(bytes: &[u8]) -> Result<[u8; 32], JsValue> {
    array("commitment", bytes)
}

#[wasm_bindgen]
pub struct P384RollingKeypair {
    inner: keys::P384RollingKeypair,
}

#[wasm_bindgen]
impl P384RollingKeypair {
    #[wasm_bindgen(js_name = fromPqSeed)]
    pub fn from_pq_seed(pq_seed: &[u8], index: u32) -> Result<P384RollingKeypair, JsValue> {
        Ok(Self {
            inner: keys::P384RollingKeypair::from_pq_seed(&array("P-384 seed", pq_seed)?, index),
        })
    }

    #[wasm_bindgen(js_name = fromMiniSecret)]
    pub fn from_mini_secret(mini_secret: &[u8], index: u32) -> Result<P384RollingKeypair, JsValue> {
        Ok(Self {
            inner: keys::P384RollingKeypair::from_mini_secret(
                &array("mini secret", mini_secret)?,
                index,
            ),
        })
    }

    #[wasm_bindgen(js_name = fromSeed)]
    pub fn from_seed(seed: &[u8], index: u32) -> P384RollingKeypair {
        Self {
            inner: keys::P384RollingKeypair::from_seed(seed, index),
        }
    }

    #[wasm_bindgen]
    pub fn recover(
        seed: &[u8],
        commitment: &[u8],
        scan_limit: u32,
    ) -> Result<P384RollingKeypair, JsValue> {
        let commitment = commitment32(commitment)?;
        Ok(Self {
            inner: keys::P384RollingKeypair::recover(seed, commitment, scan_limit)
                .map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = recoverFrom)]
    pub fn recover_from(
        seed: &[u8],
        expected_commitment: &[u8],
        start_index: u32,
        max_steps: u32,
    ) -> Result<Option<P384RollingKeypair>, JsValue> {
        let commitment = commitment32(expected_commitment)?;
        Ok(
            keys::P384RollingKeypair::recover_from(seed, commitment, start_index, max_steps)
                .map(|inner| P384RollingKeypair { inner }),
        )
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter)]
    pub fn commitment(&self) -> Vec<u8> {
        self.inner.commitment().to_vec()
    }

    #[wasm_bindgen(getter)]
    pub fn index(&self) -> u32 {
        self.inner.index()
    }

    #[wasm_bindgen]
    pub fn sign(&self, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        let sig = self.inner.sign_next_owned(payload).map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.extend_from_slice(&sig.next);
        Ok(encoded)
    }

    #[wasm_bindgen(js_name = signTransition)]
    pub fn sign_transition(
        &self,
        payload: &[u8],
        next_alg: u8,
        next_hash: &[u8],
    ) -> Result<Vec<u8>, JsValue> {
        let sig = self
            .inner
            .sign_transition(payload, next_alg, commitment32(next_hash)?)
            .map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 1 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.push(sig.next_alg);
        encoded.extend_from_slice(&sig.next_hash);
        Ok(encoded)
    }

    #[wasm_bindgen(js_name = nextKeypair)]
    pub fn next_keypair(&self) -> Result<P384RollingKeypair, JsValue> {
        Ok(Self {
            inner: self.inner.next_keypair().map_err(to_js_err)?,
        })
    }
}

#[wasm_bindgen]
pub struct PqMigrationKeypair {
    pub(crate) inner: CorePqMigrationKeypair,
}

#[wasm_bindgen]
impl PqMigrationKeypair {
    #[wasm_bindgen]
    pub fn generate() -> Result<PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CorePqMigrationKeypair::generate().map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromMiniSecret)]
    pub fn from_mini_secret(mini_secret: &[u8]) -> Result<PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CorePqMigrationKeypair::from_mini_secret(&array("mini secret", mini_secret)?)
                .map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromMnemonic)]
    pub fn from_mnemonic(
        mnemonic: &str,
        password: Option<String>,
    ) -> Result<PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CorePqMigrationKeypair::from_mnemonic(mnemonic, password.as_deref())
                .map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromPqSeed)]
    pub fn from_pq_seed(seed: &[u8]) -> Result<PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CorePqMigrationKeypair::from_pq_seed_ref(&array("PQ seed", seed)?)
                .map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter, js_name = pqSeedBytes)]
    pub fn pq_seed_bytes(&self) -> Vec<u8> {
        self.inner.pq_seed_bytes().as_slice().to_vec()
    }

    #[wasm_bindgen(js_name = p384RollingKeypair)]
    pub fn p384_rolling_keypair(&self, index: u32) -> P384RollingKeypair {
        P384RollingKeypair {
            inner: self.inner.p384_rolling_keypair(index),
        }
    }

    #[wasm_bindgen(js_name = recoverP384Rolling)]
    pub fn recover_p384_rolling(
        &self,
        expected_commitment: &[u8],
        start_index: Option<u32>,
        max_steps: Option<u32>,
    ) -> Result<Option<P384RollingKeypair>, JsValue> {
        Ok(self
            .inner
            .recover_p384_rolling(
                commitment32(expected_commitment)?,
                start_index.unwrap_or(0),
                max_steps.unwrap_or(100_000),
            )
            .map(|inner| P384RollingKeypair { inner }))
    }

    #[wasm_bindgen(js_name = signEcBinding)]
    pub fn sign_ec_binding(&self, genesis_hash: &[u8], account: &[u8]) -> Result<Vec<u8>, JsValue> {
        let genesis = address(genesis_hash)?;
        let account = address(account)?;
        let sig = self
            .inner
            .sign_ec_binding(genesis, account)
            .map_err(to_js_err)?;
        if !keys::verify_ec_binding(self.inner.public_key(), genesis, account, &sig) {
            return Err(value_err("local PQ binding signature verification failed"));
        }
        Ok(sig.to_vec())
    }

    #[wasm_bindgen]
    pub fn signer(&self, bound_address: &[u8]) -> Result<PqMigrationSigner, JsValue> {
        Ok(PqMigrationSigner {
            inner: CorePqMigrationSigner::new(self.inner.clone(), address(bound_address)?),
        })
    }
}

#[wasm_bindgen]
pub struct PqMigrationSigner {
    inner: CorePqMigrationSigner,
}

#[wasm_bindgen]
impl PqMigrationSigner {
    #[wasm_bindgen(getter)]
    pub fn address(&self) -> Vec<u8> {
        self.inner.address().to_vec()
    }

    #[wasm_bindgen(getter, js_name = boundAddress)]
    pub fn bound_address(&self) -> Vec<u8> {
        self.inner.address().to_vec()
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter, js_name = pqSeed)]
    pub fn pq_seed(&self) -> Vec<u8> {
        self.inner.key().pq_seed_bytes().as_slice().to_vec()
    }

    #[wasm_bindgen(getter, js_name = signatureVersion)]
    pub fn signature_version(&self) -> u8 {
        keys::PQ_MIGRATION_SIGNATURE_VERSION
    }

    #[wasm_bindgen(js_name = p384RollingKeypair)]
    pub fn p384_rolling_keypair(&self, index: u32) -> P384RollingKeypair {
        P384RollingKeypair {
            inner: self.inner.p384_rolling_keypair(index),
        }
    }

    #[wasm_bindgen(js_name = recoverP384Rolling)]
    pub fn recover_p384_rolling(
        &self,
        expected_commitment: &[u8],
        start_index: Option<u32>,
        max_steps: Option<u32>,
    ) -> Result<Option<P384RollingKeypair>, JsValue> {
        Ok(self
            .inner
            .recover_p384_rolling(
                commitment32(expected_commitment)?,
                start_index.unwrap_or(0),
                max_steps.unwrap_or(100_000),
            )
            .map(|inner| P384RollingKeypair { inner }))
    }

    #[wasm_bindgen(js_name = signP384Rolling)]
    pub fn sign_p384_rolling(&self, index: u32, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        let sig = self
            .inner
            .sign_p384_rolling(index, payload)
            .map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.extend_from_slice(&sig.next);
        Ok(encoded)
    }

    #[wasm_bindgen(js_name = signP384Transition)]
    pub fn sign_p384_transition(
        &self,
        index: u32,
        payload: &[u8],
        next_alg: u8,
        next_hash: &[u8],
    ) -> Result<Vec<u8>, JsValue> {
        let sig = self
            .inner
            .sign_p384_transition(index, payload, next_alg, commitment32(next_hash)?)
            .map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 1 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.push(sig.next_alg);
        encoded.extend_from_slice(&sig.next_hash);
        Ok(encoded)
    }

    #[wasm_bindgen(js_name = signReveal)]
    pub fn sign_reveal(&self, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        self.inner.sign_reveal(payload).map_err(to_js_err)
    }

    #[wasm_bindgen]
    pub fn sign(&self, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        let sig = self.inner.sign(payload).map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(sig.sig.len().saturating_add(32));
        encoded.extend_from_slice(&sig.signer);
        encoded.extend_from_slice(&sig.sig);
        Ok(encoded)
    }

    #[wasm_bindgen(js_name = signH160Binding)]
    pub fn sign_h160_binding(&self, genesis_hash: &[u8], h160: &[u8]) -> Result<Vec<u8>, JsValue> {
        let genesis = address(genesis_hash)?;
        let h160 = array::<20>("H160", h160)?;
        let payload = keys::h160_bind_pq_payload(&genesis, &h160);
        let sig = self
            .inner
            .key()
            .sign_for_address_with_randomness(keys::mapped_evm_account(&h160), &payload, &[0; 32])
            .map_err(to_js_err)?;
        Ok(sig.sig.to_vec())
    }
}

#[wasm_bindgen]
pub struct SlhPqMigrationKeypair {
    inner: CoreSlhPqMigrationKeypair,
}

#[wasm_bindgen]
impl SlhPqMigrationKeypair {
    #[wasm_bindgen]
    pub fn generate() -> Result<SlhPqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CoreSlhPqMigrationKeypair::generate().map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromMiniSecret)]
    pub fn from_mini_secret(mini_secret: &[u8]) -> Result<SlhPqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CoreSlhPqMigrationKeypair::from_mini_secret(&array("mini secret", mini_secret)?),
        })
    }

    #[wasm_bindgen(js_name = fromMnemonic)]
    pub fn from_mnemonic(
        mnemonic: &str,
        password: Option<String>,
    ) -> Result<SlhPqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CoreSlhPqMigrationKeypair::from_mnemonic(mnemonic, password.as_deref())
                .map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromPqSeed)]
    pub fn from_pq_seed(seed: &[u8]) -> Result<SlhPqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: CoreSlhPqMigrationKeypair::from_pq_seed_ref(&array("SLH PQ seed", seed)?),
        })
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter, js_name = pqSeedBytes)]
    pub fn pq_seed_bytes(&self) -> Vec<u8> {
        self.inner.pq_seed_bytes().as_slice().to_vec()
    }

    #[wasm_bindgen(js_name = signEcBinding)]
    pub fn sign_ec_binding(&self, genesis_hash: &[u8], account: &[u8]) -> Result<Vec<u8>, JsValue> {
        let genesis = address(genesis_hash)?;
        let account = address(account)?;
        let sig = self
            .inner
            .sign_ec_binding(genesis, account)
            .map_err(to_js_err)?;
        if !keys::verify_slh_ec_binding(self.inner.public_key(), genesis, account, &sig) {
            return Err(value_err("local PQ binding signature verification failed"));
        }
        Ok(sig.to_vec())
    }

    #[wasm_bindgen]
    pub fn signer(&self, bound_address: &[u8]) -> Result<SlhPqMigrationSigner, JsValue> {
        Ok(SlhPqMigrationSigner {
            inner: CoreSlhPqMigrationSigner::new(self.inner.clone(), address(bound_address)?),
        })
    }
}

#[wasm_bindgen]
pub struct SlhPqMigrationSigner {
    inner: CoreSlhPqMigrationSigner,
}

#[wasm_bindgen]
impl SlhPqMigrationSigner {
    #[wasm_bindgen(getter)]
    pub fn address(&self) -> Vec<u8> {
        self.inner.address().to_vec()
    }

    #[wasm_bindgen(getter, js_name = boundAddress)]
    pub fn bound_address(&self) -> Vec<u8> {
        self.inner.address().to_vec()
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter, js_name = signatureVersion)]
    pub fn signature_version(&self) -> u8 {
        keys::PQ_SLH_MIGRATION_SIGNATURE_VERSION
    }

    #[wasm_bindgen]
    pub fn sign(&self, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        let sig = self.inner.sign(payload).map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(sig.sig.len().saturating_add(32));
        encoded.extend_from_slice(&sig.signer);
        encoded.extend_from_slice(&sig.sig);
        Ok(encoded)
    }
}

#[wasm_bindgen]
pub struct MlDsa44PqMigrationKeypair {
    inner: CoreMlDsa44PqMigrationKeypair,
}
type MlDsa44PqMigrationKeypairInner = CoreMlDsa44PqMigrationKeypair;

#[wasm_bindgen]
impl MlDsa44PqMigrationKeypair {
    #[wasm_bindgen]
    pub fn generate() -> Result<MlDsa44PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypairInner::generate().map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromMiniSecret)]
    pub fn from_mini_secret(mini_secret: &[u8]) -> Result<MlDsa44PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypairInner::from_mini_secret(&array(
                "mini secret",
                mini_secret,
            )?),
        })
    }

    #[wasm_bindgen(js_name = fromMnemonic)]
    pub fn from_mnemonic(
        mnemonic: &str,
        password: Option<String>,
    ) -> Result<MlDsa44PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypairInner::from_mnemonic(mnemonic, password.as_deref())
                .map_err(to_js_err)?,
        })
    }

    #[wasm_bindgen(js_name = fromPqSeed)]
    pub fn from_pq_seed(seed: &[u8]) -> Result<MlDsa44PqMigrationKeypair, JsValue> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypairInner::from_pq_seed_ref(&array(
                "ML-DSA-44 seed",
                seed,
            )?),
        })
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter, js_name = pqSeedBytes)]
    pub fn pq_seed_bytes(&self) -> Vec<u8> {
        self.inner.pq_seed_bytes().as_slice().to_vec()
    }

    #[wasm_bindgen(js_name = signEcBinding)]
    pub fn sign_ec_binding(&self, genesis_hash: &[u8], account: &[u8]) -> Result<Vec<u8>, JsValue> {
        let genesis = address(genesis_hash)?;
        let account = address(account)?;
        let sig = self
            .inner
            .sign_sudo_binding(genesis, account)
            .map_err(to_js_err)?;
        if !keys::verify_ml_dsa_44_sudo_binding(self.inner.public_key(), genesis, account, &sig) {
            return Err(value_err(
                "local ML-DSA-44 binding signature verification failed",
            ));
        }
        Ok(sig.to_vec())
    }

    #[wasm_bindgen]
    pub fn signer(&self, bound_address: &[u8]) -> Result<MlDsa44PqMigrationSigner, JsValue> {
        Ok(MlDsa44PqMigrationSigner {
            inner: CoreMlDsa44PqMigrationSigner::new(self.inner.clone(), address(bound_address)?),
        })
    }
}

#[wasm_bindgen]
pub struct MlDsa44PqMigrationSigner {
    inner: CoreMlDsa44PqMigrationSigner,
}

#[wasm_bindgen]
impl MlDsa44PqMigrationSigner {
    #[wasm_bindgen(getter)]
    pub fn address(&self) -> Vec<u8> {
        self.inner.address().to_vec()
    }

    #[wasm_bindgen(getter, js_name = boundAddress)]
    pub fn bound_address(&self) -> Vec<u8> {
        self.inner.address().to_vec()
    }

    #[wasm_bindgen(getter, js_name = publicKey)]
    pub fn public_key(&self) -> Vec<u8> {
        self.inner.public_key().to_vec()
    }

    #[wasm_bindgen(getter, js_name = signatureVersion)]
    pub fn signature_version(&self) -> u8 {
        keys::PQ_ML_DSA_44_SIGNATURE_VERSION
    }

    #[wasm_bindgen]
    pub fn sign(&self, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        let sig = self.inner.sign(payload).map_err(to_js_err)?;
        let mut encoded = Vec::with_capacity(sig.sig.len().saturating_add(32));
        encoded.extend_from_slice(&sig.signer);
        encoded.extend_from_slice(&sig.sig);
        Ok(encoded)
    }
}

#[wasm_bindgen(js_name = pqMigrationSignatureVersion)]
pub fn pq_migration_signature_version() -> u8 {
    keys::PQ_MIGRATION_SIGNATURE_VERSION
}

#[wasm_bindgen(js_name = pqSlhMigrationSignatureVersion)]
pub fn pq_slh_migration_signature_version() -> u8 {
    keys::PQ_SLH_MIGRATION_SIGNATURE_VERSION
}

#[wasm_bindgen(js_name = pqMlDsa44SignatureVersion)]
pub fn pq_ml_dsa_44_signature_version() -> u8 {
    keys::PQ_ML_DSA_44_SIGNATURE_VERSION
}

#[wasm_bindgen(js_name = verifyPqTransaction)]
pub fn verify_pq_transaction(public_key: &[u8], payload: &[u8], signature: &[u8]) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_PUBLIC_KEY_LEN], _> = public_key.try_into() else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_SIGNATURE_LEN], _> = signature.try_into() else {
        return false;
    };
    keys::verify_pq_transaction(public_key, payload, signature)
}

#[wasm_bindgen(js_name = verifySlhPqTransaction)]
pub fn verify_slh_pq_transaction(public_key: &[u8], payload: &[u8], signature: &[u8]) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_SLH_PUBLIC_KEY_LEN], _> = public_key.try_into()
    else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_SLH_SIGNATURE_LEN], _> = signature.try_into() else {
        return false;
    };
    keys::verify_slh_pq_transaction(public_key, payload, signature)
}

#[wasm_bindgen(js_name = verifyMlDsa44PqTransaction)]
pub fn verify_ml_dsa_44_pq_transaction(
    public_key: &[u8],
    payload: &[u8],
    signature: &[u8],
) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_ML_DSA_44_PUBLIC_KEY_LEN], _> = public_key.try_into()
    else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_ML_DSA_44_SIGNATURE_LEN], _> = signature.try_into()
    else {
        return false;
    };
    keys::verify_ml_dsa_44_pq_transaction(public_key, payload, signature)
}

#[wasm_bindgen(js_name = verifyP384RollingSignature)]
pub fn verify_p384_rolling_signature(
    public_key: &[u8],
    signature: &[u8],
    payload: &[u8],
    next: &[u8],
) -> bool {
    let (Ok(pk), Ok(sig), Ok(next)) =
        (public_key.try_into(), signature.try_into(), next.try_into())
    else {
        return false;
    };
    keys::verify_p384_rolling_signature(pk, sig, payload, next)
}

#[wasm_bindgen(js_name = verifyP384TransitionSignature)]
pub fn verify_p384_transition_signature(
    public_key: &[u8],
    signature: &[u8],
    payload: &[u8],
    next_alg: u8,
    next_hash: &[u8],
) -> bool {
    let (Ok(pk), Ok(sig), Ok(next_hash)) = (
        public_key.try_into(),
        signature.try_into(),
        next_hash.try_into(),
    ) else {
        return false;
    };
    keys::verify_p384_transition_signature(pk, sig, payload, next_alg, next_hash)
}

#[wasm_bindgen(js_name = miniSecretFromMnemonic)]
pub fn mini_secret_from_mnemonic(
    mnemonic: &str,
    password: Option<String>,
) -> Result<Vec<u8>, JsValue> {
    let secret =
        core_mini_secret_from_mnemonic(mnemonic, password.as_deref()).map_err(to_js_err)?;
    Ok(secret.as_slice().to_vec())
}

#[wasm_bindgen(js_name = derivePqSeed)]
pub fn derive_pq_seed(mini_secret: &[u8]) -> Result<Vec<u8>, JsValue> {
    Ok(keys::derive_pq_seed(&array("mini secret", mini_secret)?)
        .as_slice()
        .to_vec())
}

#[wasm_bindgen(js_name = deriveSlhPqSeed)]
pub fn derive_slh_pq_seed(mini_secret: &[u8]) -> Result<Vec<u8>, JsValue> {
    Ok(
        keys::derive_slh_pq_seed(&array("mini secret", mini_secret)?)
            .as_slice()
            .to_vec(),
    )
}

#[wasm_bindgen(js_name = deriveMlDsa44Seed)]
pub fn derive_ml_dsa_44_seed(mini_secret: &[u8]) -> Result<Vec<u8>, JsValue> {
    Ok(
        keys::derive_ml_dsa_44_seed(&array("mini secret", mini_secret)?)
            .as_slice()
            .to_vec(),
    )
}

#[wasm_bindgen(js_name = deriveSubstrateSuriAddress)]
pub fn derive_substrate_suri_address(
    mnemonic: &str,
    password: Option<String>,
    suri_path: Option<String>,
    classical_scheme: Option<u8>,
) -> Result<Vec<u8>, JsValue> {
    keys::derive_substrate_suri_address(
        mnemonic,
        password.as_deref(),
        suri_path.as_deref().unwrap_or(""),
        classical_scheme.unwrap_or(0),
    )
    .map(|addr| addr.to_vec())
    .map_err(to_js_err)
}

#[wasm_bindgen(js_name = deriveSubstrateSuriPqSeed)]
pub fn derive_substrate_suri_pq_seed(
    mnemonic: &str,
    password: Option<String>,
    suri_path: Option<String>,
    classical_scheme: Option<u8>,
) -> Result<Vec<u8>, JsValue> {
    let seed = keys::derive_substrate_suri_pq_seed(
        mnemonic,
        password.as_deref(),
        suri_path.as_deref().unwrap_or(""),
        classical_scheme.unwrap_or(0),
    )
    .map_err(to_js_err)?;
    Ok(seed.as_slice().to_vec())
}

#[wasm_bindgen(js_name = bip39SeedFromMnemonic)]
pub fn bip39_seed_from_mnemonic(
    phrase: &str,
    passphrase: Option<String>,
) -> Result<Vec<u8>, JsValue> {
    let seed = keys::bip39_seed_from_mnemonic(phrase, passphrase.as_deref().unwrap_or(""))
        .map_err(to_js_err)?;
    Ok(seed.as_slice().to_vec())
}

#[wasm_bindgen(js_name = parseBip32Path)]
pub fn parse_bip32_path(path: &str) -> Result<Vec<u32>, JsValue> {
    keys::parse_bip32_path(path).map_err(to_js_err)
}

#[wasm_bindgen(js_name = ledgerPath)]
pub fn ledger_path(account: Option<u32>, index: Option<u32>) -> Result<Vec<u32>, JsValue> {
    keys::ledger_path(account.unwrap_or(0), index.unwrap_or(0))
        .map(|p| p.to_vec())
        .map_err(to_js_err)
}

#[wasm_bindgen(js_name = defaultEvmPath)]
pub fn default_evm_path(index: Option<u32>) -> Result<Vec<u32>, JsValue> {
    keys::default_evm_path(index.unwrap_or(0))
        .map(|p| p.to_vec())
        .map_err(to_js_err)
}

#[wasm_bindgen(js_name = deriveLedgerAddress)]
pub fn derive_ledger_address(seed: &[u8], path: Vec<u32>) -> Result<Vec<u8>, JsValue> {
    keys::derive_ledger_address(&array("BIP39 seed", seed)?, &path)
        .map(|addr| addr.to_vec())
        .map_err(to_js_err)
}

#[wasm_bindgen(js_name = deriveEvmAddress)]
pub fn derive_evm_address(seed: &[u8], path: Vec<u32>) -> Result<Vec<u8>, JsValue> {
    keys::derive_evm_address(&array("BIP39 seed", seed)?, &path)
        .map(|addr| addr.to_vec())
        .map_err(to_js_err)
}

#[wasm_bindgen(js_name = deriveLedgerPqSeed)]
pub fn derive_ledger_pq_seed(seed: &[u8], path: Vec<u32>) -> Result<Vec<u8>, JsValue> {
    let out = keys::derive_ledger_pq_seed(&array("BIP39 seed", seed)?, &path).map_err(to_js_err)?;
    Ok(out.as_slice().to_vec())
}

#[wasm_bindgen(js_name = deriveEvmPqSeed)]
pub fn derive_evm_pq_seed(seed: &[u8], path: Vec<u32>) -> Result<Vec<u8>, JsValue> {
    let out = keys::derive_evm_pq_seed(&array("BIP39 seed", seed)?, &path).map_err(to_js_err)?;
    Ok(out.as_slice().to_vec())
}

#[wasm_bindgen(js_name = deriveLedgerHashedV1Seed)]
pub fn derive_ledger_hashed_v1_seed(seed: &[u8], path: Vec<u32>) -> Result<Vec<u8>, JsValue> {
    let out = keys::derive_ledger_hashed_v1_seed(&array("BIP39 seed", seed)?, &path)
        .map_err(to_js_err)?;
    Ok(out.as_slice().to_vec())
}

#[wasm_bindgen(js_name = deriveEvmHashedV1Seed)]
pub fn derive_evm_hashed_v1_seed(seed: &[u8], path: Vec<u32>) -> Result<Vec<u8>, JsValue> {
    let out =
        keys::derive_evm_hashed_v1_seed(&array("BIP39 seed", seed)?, &path).map_err(to_js_err)?;
    Ok(out.as_slice().to_vec())
}
