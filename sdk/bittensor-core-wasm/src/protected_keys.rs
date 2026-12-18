use crate::errors::{to_js_err, value_err};
use crate::keys::Keypair;
use bittensor_core::keys;
use wasm_bindgen::prelude::*;

fn array<const N: usize>(value: &[u8]) -> Result<[u8; N], JsValue> {
    value
        .try_into()
        .map_err(|_| value_err(format!("expected {N} bytes")))
}
#[wasm_bindgen]
impl Keypair {
    #[wasm_bindgen(js_name = dummyAuthorization)]
    pub fn dummy_authorization(&self) -> Result<Vec<u8>, JsValue> {
        keys::dummy_authorization(self.inner.crypto_type(), self.inner.public_key_bytes())
            .map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = publicOnly)]
    pub fn public_only(&self) -> Result<Keypair, JsValue> {
        Ok(Keypair {
            inner: self.inner.public_only().map_err(to_js_err)?,
        })
    }
    #[wasm_bindgen(js_name = authorizationGeneration)]
    pub fn authorization_generation(&self) -> Result<u64, JsValue> {
        self.inner.authorization_generation().map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = authorizationDescriptor)]
    pub fn authorization_descriptor(&self) -> Result<Vec<u8>, JsValue> {
        self.inner.authorization_descriptor().map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = authorizationPublicKey)]
    pub fn authorization_public_key(&self) -> Result<Vec<u8>, JsValue> {
        self.inner.authorization_public_key().map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = authorizationCommitment)]
    pub fn authorization_commitment(&self, generation: u64) -> Result<Vec<u8>, JsValue> {
        self.inner
            .authorization_commitment(generation)
            .map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = authorizationCurrentCommitment)]
    pub fn authorization_current_commitment(&self) -> Result<Vec<u8>, JsValue> {
        self.inner
            .authorization_current_commitment()
            .map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = authorizationNextCommitment)]
    pub fn authorization_next_commitment(&self) -> Result<Vec<u8>, JsValue> {
        self.inner
            .authorization_next_commitment()
            .map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = receivingAddress)]
    pub fn receiving_address(&self) -> Result<String, JsValue> {
        self.inner.hashed_receiving_address().map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = signAuthorization)]
    pub fn sign_authorization(&self, payload: &[u8]) -> Result<Vec<u8>, JsValue> {
        self.inner.sign_authorization(payload).map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = pqProfile)]
    pub fn pq_profile(&self) -> Result<u8, JsValue> {
        self.inner.mldsa_profile().map_err(to_js_err)
    }
    #[wasm_bindgen(js_name = fromHashedDescriptorForAccount)]
    pub fn from_hashed_descriptor_for_account(
        descriptor: &[u8],
        account: &[u8],
        ss58_format: Option<u16>,
    ) -> Result<Keypair, JsValue> {
        Ok(Keypair {
            inner: keys::Keypair::from_hashed_descriptor_for_account(
                descriptor,
                array(account)?,
                ss58_format.unwrap_or(keys::DEFAULT_SS58_FORMAT),
            )
            .map_err(to_js_err)?,
        })
    }
    #[wasm_bindgen(js_name = fromMigratedSeed)]
    pub fn from_migrated_seed(
        master_seed: &[u8],
        account: &[u8],
        crypto_type: Option<u8>,
        ss58_format: Option<u16>,
    ) -> Result<Keypair, JsValue> {
        Ok(Keypair {
            inner: keys::Keypair::from_migrated_seed(
                &array(master_seed)?,
                array(account)?,
                crypto_type.unwrap_or(keys::CRYPTO_HASHED),
                ss58_format.unwrap_or(keys::DEFAULT_SS58_FORMAT),
            )
            .map_err(to_js_err)?,
        })
    }
    #[wasm_bindgen(js_name = withMigratedAccount)]
    pub fn with_migrated_account(&self, account: &[u8]) -> Result<Keypair, JsValue> {
        Ok(Keypair {
            inner: self
                .inner
                .with_migrated_account(array(account)?)
                .map_err(to_js_err)?,
        })
    }
    #[wasm_bindgen(getter, js_name = migratedAccountId)]
    pub fn migrated_account_id(&self) -> Option<Vec<u8>> {
        self.inner
            .migrated_account_id()
            .map(|account| account.to_vec())
    }
}
#[wasm_bindgen(js_name = hashedV1AlgByte)]
pub fn hashed_v1_alg_byte(crypto_type: u8) -> Result<u8, JsValue> {
    keys::hashed_v1_alg_byte(crypto_type).map_err(to_js_err)
}
#[wasm_bindgen(js_name = deriveHashedV1MigrationSeed)]
pub fn derive_hashed_v1_migration_seed(mini_secret: &[u8]) -> Result<Vec<u8>, JsValue> {
    Ok(keys::derive_hashed_v1_migration_seed(&array(mini_secret)?)
        .as_slice()
        .to_vec())
}
#[wasm_bindgen(js_name = scopeHashedV1MigrationSeed)]
pub fn scope_hashed_v1_migration_seed(
    seed: &[u8],
    account: &[u8],
    genesis: &[u8],
    algorithm: u8,
) -> Result<Vec<u8>, JsValue> {
    Ok(keys::scope_hashed_v1_migration_seed(
        &array(seed)?,
        &array(account)?,
        &array(genesis)?,
        algorithm,
    )
    .map_err(to_js_err)?
    .as_slice()
    .to_vec())
}
#[wasm_bindgen(js_name = deriveSubstrateSuriHashedV1Seed)]
pub fn derive_substrate_suri_hashed_v1_seed(
    mnemonic: &str,
    password: Option<String>,
    suri_path: Option<String>,
    classical_scheme: Option<u8>,
) -> Result<Vec<u8>, JsValue> {
    Ok(keys::derive_substrate_suri_hashed_v1_seed(
        mnemonic,
        password.as_deref(),
        suri_path.as_deref().unwrap_or(""),
        classical_scheme.unwrap_or(0),
    )
    .map_err(to_js_err)?
    .as_slice()
    .to_vec())
}
#[wasm_bindgen(js_name = rejectsLegacyPublicKeys)]
pub fn rejects_legacy_public_keys(account: &[u8]) -> Result<bool, JsValue> {
    Ok(keys::rejects_legacy_public_keys(&array(account)?))
}
#[wasm_bindgen(js_name = decodeReceivingAddress)]
pub fn decode_receiving_address(address: &str) -> Result<Vec<u8>, JsValue> {
    keys::decode_hashed_receiving_address(address).map_err(to_js_err)
}
#[wasm_bindgen(js_name = encodeReceivingAddress)]
pub fn encode_receiving_address(descriptor: &[u8]) -> Result<String, JsValue> {
    keys::encode_hashed_receiving_address(descriptor).map_err(to_js_err)
}
#[wasm_bindgen(js_name = verifyAuthorization)]
pub fn verify_authorization(
    proof: &[u8],
    payload: &[u8],
    descriptor: &[u8],
    generation: u64,
    commitment: &[u8],
    account: Option<Vec<u8>>,
) -> Result<bool, JsValue> {
    if descriptor.first() == Some(&2) {
        keys::verify_mldsa_authorization(
            proof,
            payload,
            descriptor,
            generation,
            &array(commitment)?,
        )
        .map_err(to_js_err)
    } else {
        let account = account.as_deref().map(array).transpose()?;
        keys::verify_hashed_authorization_for_account(
            proof,
            payload,
            descriptor,
            generation,
            &array(commitment)?,
            account,
        )
        .map_err(to_js_err)
    }
}
