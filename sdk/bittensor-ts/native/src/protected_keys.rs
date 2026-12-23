use crate::buffer::Buffer;
use crate::errors::{invalid_arg, CoreResultExt, NapiResult};
use crate::keys::NativeKeypair;

use bittensor_core::keys;
use napi::bindgen_prelude::BigInt;
use napi_derive::napi;

fn u64_value(value: BigInt) -> NapiResult<u64> {
    let (negative, value, lossless) = value.get_u64();
    if negative || !lossless {
        return Err(invalid_arg("value must fit u64"));
    }
    Ok(value)
}
fn array<const N: usize>(value: &[u8]) -> NapiResult<[u8; N]> {
    value
        .try_into()
        .map_err(|_| invalid_arg(format!("expected {N} bytes")))
}

#[napi]
impl NativeKeypair {
    #[napi]
    pub fn dummy_authorization(&self) -> NapiResult<Buffer> {
        keys::dummy_authorization(self.inner.crypto_type(), self.inner.public_key_bytes())
            .napi()
            .map(Into::into)
    }
    #[napi(getter)]
    pub fn account_type(&self) -> String {
        self.inner.account_type().into()
    }
    #[napi(getter)]
    pub fn signing_scheme(&self) -> String {
        self.inner.signing_scheme().into()
    }
    #[napi]
    pub fn public_only(&self) -> NapiResult<NativeKeypair> {
        Ok(NativeKeypair {
            inner: self.inner.public_only().napi()?,
        })
    }
    #[napi]
    pub fn at_generation(&self, generation: BigInt) -> NapiResult<NativeKeypair> {
        Ok(NativeKeypair {
            inner: self.inner.at_generation(u64_value(generation)?).napi()?,
        })
    }
    #[napi]
    pub fn authorization_generation(&self) -> NapiResult<BigInt> {
        self.inner
            .authorization_generation()
            .napi()
            .map(BigInt::from)
    }
    #[napi]
    pub fn authorization_descriptor(&self) -> NapiResult<Buffer> {
        self.inner.authorization_descriptor().napi().map(Into::into)
    }
    #[napi]
    pub fn authorization_public_key(&self) -> NapiResult<Buffer> {
        self.inner.authorization_public_key().napi().map(Into::into)
    }
    #[napi]
    pub fn authorization_commitment(&self, generation: BigInt) -> NapiResult<Buffer> {
        self.inner
            .authorization_commitment(u64_value(generation)?)
            .napi()
            .map(Into::into)
    }
    #[napi]
    pub fn authorization_current_commitment(&self) -> NapiResult<Buffer> {
        self.inner
            .authorization_current_commitment()
            .napi()
            .map(Into::into)
    }
    #[napi]
    pub fn authorization_next_commitment(&self) -> NapiResult<Buffer> {
        self.inner
            .authorization_next_commitment()
            .napi()
            .map(Into::into)
    }
    #[napi]
    pub fn receiving_address(&self) -> NapiResult<String> {
        self.inner.hashed_receiving_address().napi()
    }
    #[napi]
    pub fn sign_authorization(&self, payload: Buffer) -> NapiResult<Buffer> {
        self.inner
            .sign_authorization(&payload)
            .napi()
            .map(Into::into)
    }
    #[napi]
    pub fn pq_profile(&self) -> NapiResult<u8> {
        self.inner.mldsa_profile().napi()
    }
    #[napi]
    pub fn with_migrated_account(&self, account: Buffer) -> NapiResult<NativeKeypair> {
        Ok(NativeKeypair {
            inner: self.inner.with_migrated_account(array(&account)?).napi()?,
        })
    }
    #[napi(getter)]
    pub fn migrated_account_id(&self) -> Option<Buffer> {
        self.inner
            .migrated_account_id()
            .map(|account| account.to_vec().into())
    }
}
#[napi]
pub fn keypair_from_descriptor(descriptor: Buffer, ss58_format: u16) -> NapiResult<NativeKeypair> {
    Ok(NativeKeypair {
        inner: keys::Keypair::from_hashed_descriptor(&descriptor, ss58_format).napi()?,
    })
}
#[napi(js_name = "keypairFromHashedDescriptorForAccount")]
pub fn keypair_from_hashed_descriptor_for_account(
    descriptor: Buffer,
    account: Buffer,
    ss58_format: Option<u16>,
) -> NapiResult<NativeKeypair> {
    Ok(NativeKeypair {
        inner: keys::Keypair::from_hashed_descriptor_for_account(
            &descriptor,
            array(&account)?,
            ss58_format.unwrap_or(keys::DEFAULT_SS58_FORMAT),
        )
        .napi()?,
    })
}
#[napi(js_name = "keypairFromMigratedSeed")]
pub fn keypair_from_migrated_seed(
    master_seed: Buffer,
    account: Buffer,
    crypto_type: Option<u8>,
    ss58_format: Option<u16>,
) -> NapiResult<NativeKeypair> {
    Ok(NativeKeypair {
        inner: keys::Keypair::from_migrated_seed(
            &array(&master_seed)?,
            array(&account)?,
            crypto_type.unwrap_or(keys::CRYPTO_HASHED),
            ss58_format.unwrap_or(keys::DEFAULT_SS58_FORMAT),
        )
        .napi()?,
    })
}
#[napi(js_name = "hashedV1AlgByte")]
pub fn hashed_v1_alg_byte(crypto_type: u8) -> NapiResult<u8> {
    keys::hashed_v1_alg_byte(crypto_type).napi()
}
#[napi(js_name = "deriveHashedV1MigrationSeed")]
pub fn derive_hashed_v1_migration_seed(mini_secret: Buffer) -> NapiResult<Buffer> {
    Ok(keys::derive_hashed_v1_migration_seed(&array(&mini_secret)?)
        .as_slice()
        .to_vec()
        .into())
}
#[napi(js_name = "scopeHashedV1MigrationSeed")]
pub fn scope_hashed_v1_migration_seed(
    seed: Buffer,
    account: Buffer,
    genesis: Buffer,
    algorithm: u8,
) -> NapiResult<Buffer> {
    Ok(keys::scope_hashed_v1_migration_seed(
        &array(&seed)?,
        &array(&account)?,
        &array(&genesis)?,
        algorithm,
    )
    .napi()?
    .as_slice()
    .to_vec()
    .into())
}
#[napi(js_name = "deriveSubstrateSuriHashedV1Seed")]
pub fn derive_substrate_suri_hashed_v1_seed(
    mnemonic: String,
    password: Option<String>,
    suri_path: Option<String>,
    classical_scheme: Option<u8>,
) -> NapiResult<Buffer> {
    Ok(keys::derive_substrate_suri_hashed_v1_seed(
        &mnemonic,
        password.as_deref(),
        suri_path.as_deref().unwrap_or(""),
        classical_scheme.unwrap_or(0),
    )
    .napi()?
    .as_slice()
    .to_vec()
    .into())
}
#[napi(js_name = "rejectsLegacyPublicKeys")]
pub fn rejects_legacy_public_keys(account: Buffer) -> NapiResult<bool> {
    Ok(keys::rejects_legacy_public_keys(&array(&account)?))
}
#[napi(object)]
pub struct NativePqConsensusKeys {
    pub aura: Buffer,
    pub grandpa: Buffer,
    pub aura_proof_of_possession: Buffer,
    pub grandpa_proof_of_possession: Buffer,
}
impl From<keys::PqConsensusKeys> for NativePqConsensusKeys {
    fn from(value: keys::PqConsensusKeys) -> Self {
        Self {
            aura: value.aura.into(),
            grandpa: value.grandpa.into(),
            aura_proof_of_possession: value.aura_proof_of_possession.into(),
            grandpa_proof_of_possession: value.grandpa_proof_of_possession.into(),
        }
    }
}
#[napi(js_name = "pqConsensusKeysDecode")]
pub fn pq_consensus_keys_decode(data: Buffer) -> NapiResult<NativePqConsensusKeys> {
    keys::PqConsensusKeys::decode(&data).map(Into::into).napi()
}
#[napi(js_name = "pqConsensusKeysDecodeForScheme")]
pub fn pq_consensus_keys_decode_for_scheme(
    data: Buffer,
    scheme: String,
) -> NapiResult<NativePqConsensusKeys> {
    keys::PqConsensusKeys::decode_for_scheme(&data, &scheme)
        .map(Into::into)
        .napi()
}
#[napi]
pub fn decode_receiving_address(address: String) -> NapiResult<Buffer> {
    keys::decode_hashed_receiving_address(&address)
        .napi()
        .map(Into::into)
}
#[napi]
pub fn encode_receiving_address(descriptor: Buffer) -> NapiResult<String> {
    keys::encode_hashed_receiving_address(&descriptor).napi()
}
#[napi]
pub fn verify_authorization(
    proof: Buffer,
    payload: Buffer,
    descriptor: Buffer,
    generation: BigInt,
    commitment: Buffer,
    account: Option<Buffer>,
) -> NapiResult<bool> {
    let generation = u64_value(generation)?;
    if descriptor.first() == Some(&2) {
        keys::verify_mldsa_authorization(
            &proof,
            &payload,
            &descriptor,
            generation,
            &array(&commitment)?,
        )
        .napi()
    } else {
        let account = account.map(|raw| array(&raw)).transpose()?;
        keys::verify_hashed_authorization_for_account(
            &proof,
            &payload,
            &descriptor,
            generation,
            &array(&commitment)?,
            account,
        )
        .napi()
    }
}
