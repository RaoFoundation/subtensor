//! Node-API bindings for PQ migration wallets, P-384 rolling keys, SLH-DSA, ML-DSA-44,
//! BIP39/BIP32 seed derivation, and local RISC Zero ZK migration proving.

use std::path::Path;

use bittensor_core::keyfiles::{decrypt_keyfile_data, encrypt_keyfile_data, read_keyfile_bytes};
use bittensor_core::keys::{
    self, mini_secret_from_mnemonic as core_mini_secret_from_mnemonic, MlDsa44PqMigrationKeypair,
    PqMigrationKeypair, SlhPqMigrationKeypair,
};
use bittensor_core::signers::{MlDsa44PqMigrationSigner, PqMigrationSigner, SlhPqMigrationSigner};
use codec::Encode;
use napi::bindgen_prelude::AsyncTask;
use napi::{Env, Task};
use napi_derive::napi;
use zeroize::Zeroizing;

use crate::buffer::Buffer;
use crate::errors::{invalid_arg, CoreResultExt, NapiResult};

fn array<const N: usize>(name: &str, bytes: &[u8]) -> NapiResult<[u8; N]> {
    bytes
        .try_into()
        .map_err(|_| invalid_arg(format!("{name} must be {N} bytes")))
}

fn address(bytes: &[u8]) -> NapiResult<[u8; 32]> {
    array("address", bytes)
}

fn commitment32(bytes: &[u8]) -> NapiResult<[u8; 32]> {
    array("commitment", bytes)
}

#[napi]
pub struct NativeLoadedPqKeypair {
    keypair: NativePqMigrationKeypair,
    bound_address: [u8; 32],
}

#[napi]
impl NativeLoadedPqKeypair {
    #[napi(getter)]
    pub fn keypair(&self) -> NativePqMigrationKeypair {
        self.keypair.clone()
    }

    #[napi(getter)]
    pub fn bound_address(&self) -> Buffer {
        self.bound_address.to_vec().into()
    }
}

#[napi]
pub struct NativeLoadedSlhPqKeypair {
    keypair: NativeSlhPqMigrationKeypair,
    bound_address: [u8; 32],
}

#[napi]
impl NativeLoadedSlhPqKeypair {
    #[napi(getter)]
    pub fn keypair(&self) -> NativeSlhPqMigrationKeypair {
        self.keypair.clone()
    }

    #[napi(getter)]
    pub fn bound_address(&self) -> Buffer {
        self.bound_address.to_vec().into()
    }
}

#[napi]
pub struct NativeLoadedMlDsa44PqKeypair {
    keypair: NativeMlDsa44PqMigrationKeypair,
    bound_address: [u8; 32],
}

#[napi]
impl NativeLoadedMlDsa44PqKeypair {
    #[napi(getter)]
    pub fn keypair(&self) -> NativeMlDsa44PqMigrationKeypair {
        self.keypair.clone()
    }

    #[napi(getter)]
    pub fn bound_address(&self) -> Buffer {
        self.bound_address.to_vec().into()
    }
}

#[napi]
pub struct NativeP384RollingKeypair {
    inner: keys::P384RollingKeypair,
}

#[napi]
impl NativeP384RollingKeypair {
    #[napi(factory, js_name = "fromPqSeed")]
    pub fn from_pq_seed(pq_seed: Buffer, index: u32) -> napi::Result<Self> {
        Ok(Self {
            inner: keys::P384RollingKeypair::from_pq_seed(&array("P-384 seed", &pq_seed)?, index),
        })
    }

    #[napi(factory, js_name = "fromMiniSecret")]
    pub fn from_mini_secret(mini_secret: Buffer, index: u32) -> napi::Result<Self> {
        Ok(Self {
            inner: keys::P384RollingKeypair::from_mini_secret(
                &array("mini secret", &mini_secret)?,
                index,
            ),
        })
    }

    #[napi(factory, js_name = "fromSeed")]
    pub fn from_seed(seed: Buffer, index: u32) -> Self {
        Self {
            inner: keys::P384RollingKeypair::from_seed(&seed, index),
        }
    }

    #[napi(factory, js_name = "recover")]
    pub fn recover(seed: Buffer, commitment: Buffer, scan_limit: u32) -> napi::Result<Self> {
        let commitment = commitment32(&commitment)?;
        Ok(Self {
            inner: keys::P384RollingKeypair::recover(&seed, commitment, scan_limit).napi()?,
        })
    }

    #[napi(js_name = "recoverFrom")]
    pub fn recover_from(
        seed: Buffer,
        expected_commitment: Buffer,
        start_index: u32,
        max_steps: u32,
    ) -> NapiResult<Option<NativeP384RollingKeypair>> {
        let commitment = commitment32(&expected_commitment)?;
        Ok(
            keys::P384RollingKeypair::recover_from(&seed, commitment, start_index, max_steps)
                .map(|inner| NativeP384RollingKeypair { inner }),
        )
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn commitment(&self) -> Buffer {
        self.inner.commitment().to_vec().into()
    }

    #[napi(getter)]
    pub fn index(&self) -> u32 {
        self.inner.index()
    }

    #[napi]
    pub fn sign(&self, payload: Buffer) -> NapiResult<Buffer> {
        let sig = self.inner.sign_next_owned(&payload).napi()?;
        let mut encoded = Vec::with_capacity(49 + 96 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.extend_from_slice(&sig.next);
        Ok(encoded.into())
    }

    #[napi]
    pub fn sign_transition(
        &self,
        payload: Buffer,
        next_alg: u8,
        next_hash: Buffer,
    ) -> NapiResult<Buffer> {
        let sig = self
            .inner
            .sign_transition(&payload, next_alg, commitment32(&next_hash)?)
            .napi()?;
        let mut encoded = Vec::with_capacity(49 + 96 + 1 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.push(sig.next_alg);
        encoded.extend_from_slice(&sig.next_hash);
        Ok(encoded.into())
    }

    #[napi]
    pub fn next_keypair(&self) -> NapiResult<NativeP384RollingKeypair> {
        Ok(Self {
            inner: self.inner.next_keypair().napi()?,
        })
    }
}

#[napi]
#[derive(Clone)]
pub struct NativePqMigrationKeypair {
    pub(crate) inner: PqMigrationKeypair,
}

#[napi]
impl NativePqMigrationKeypair {
    #[napi(factory)]
    pub fn generate() -> napi::Result<Self> {
        Ok(Self {
            inner: PqMigrationKeypair::generate().napi()?,
        })
    }

    #[napi(factory, js_name = "fromMiniSecret")]
    pub fn from_mini_secret(mini_secret: Buffer) -> napi::Result<Self> {
        Ok(Self {
            inner: PqMigrationKeypair::from_mini_secret(&array("mini secret", &mini_secret)?)
                .napi()?,
        })
    }

    #[napi(factory, js_name = "fromMnemonic")]
    pub fn from_mnemonic(mnemonic: String, password: Option<String>) -> napi::Result<Self> {
        let mnemonic = Zeroizing::new(mnemonic);
        let password = password.map(Zeroizing::new);
        Ok(Self {
            inner: PqMigrationKeypair::from_mnemonic(
                &mnemonic,
                password.as_deref().map(String::as_str),
            )
            .napi()?,
        })
    }

    #[napi(factory, js_name = "fromPqSeed")]
    pub fn from_pq_seed(seed: Buffer) -> napi::Result<Self> {
        Ok(Self {
            inner: PqMigrationKeypair::from_pq_seed_ref(&array("PQ seed", &seed)?).napi()?,
        })
    }

    #[napi]
    pub fn load(
        path: String,
        password: String,
        bound_address: Option<Buffer>,
    ) -> NapiResult<NativeLoadedPqKeypair> {
        let password = Zeroizing::new(password);
        let encrypted = read_keyfile_bytes(Path::new(&path)).napi()?;
        let plain = decrypt_keyfile_data(&encrypted, Some(&password)).napi()?;
        let expected = bound_address.as_deref().map(address).transpose()?;
        let (inner, addr) = keys::pq_keypair_from_keyfile_data(&plain, expected).napi()?;
        Ok(NativeLoadedPqKeypair {
            keypair: Self { inner },
            bound_address: addr,
        })
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn pq_seed_bytes(&self) -> Buffer {
        self.inner.pq_seed_bytes().as_slice().to_vec().into()
    }

    #[napi]
    pub fn p384_rolling_keypair(&self, index: u32) -> NativeP384RollingKeypair {
        NativeP384RollingKeypair {
            inner: self.inner.p384_rolling_keypair(index),
        }
    }

    #[napi]
    pub fn recover_p384_rolling(
        &self,
        expected_commitment: Buffer,
        start_index: Option<u32>,
        max_steps: Option<u32>,
    ) -> NapiResult<Option<NativeP384RollingKeypair>> {
        Ok(self
            .inner
            .recover_p384_rolling(
                commitment32(&expected_commitment)?,
                start_index.unwrap_or(0),
                max_steps.unwrap_or(100_000),
            )
            .map(|inner| NativeP384RollingKeypair { inner }))
    }

    #[napi]
    pub fn sign_ec_binding(&self, genesis_hash: Buffer, account: Buffer) -> NapiResult<Buffer> {
        let genesis = address(&genesis_hash)?;
        let account = address(&account)?;
        let sig = self.inner.sign_ec_binding(genesis, account).napi()?;
        if !keys::verify_ec_binding(self.inner.public_key(), genesis, account, &sig) {
            return Err(invalid_arg(
                "local PQ binding signature verification failed",
            ));
        }
        Ok(sig.to_vec().into())
    }

    #[napi]
    pub fn signer(&self, bound_address: Buffer) -> NapiResult<NativePqMigrationSigner> {
        Ok(NativePqMigrationSigner {
            inner: PqMigrationSigner::new(self.inner.clone(), address(&bound_address)?),
        })
    }

    #[napi]
    pub fn save(
        &self,
        path: String,
        password: String,
        bound_address: Buffer,
        overwrite: Option<bool>,
    ) -> NapiResult<()> {
        let password = Zeroizing::new(password);
        let plain = keys::pq_keyfile_data(&self.inner, address(&bound_address)?, 42).napi()?;
        let encrypted = encrypt_keyfile_data(&plain, &password).napi()?;
        bittensor_core::keyfiles::write_keyfile_atomic(
            Path::new(&path),
            &encrypted,
            overwrite.unwrap_or(false),
        )
        .napi()
    }
}

#[napi]
pub struct NativePqMigrationSigner {
    inner: PqMigrationSigner,
}

#[napi]
impl NativePqMigrationSigner {
    #[napi(factory, js_name = "fromKeyfile")]
    pub fn from_keyfile(
        path: String,
        password: String,
        bound_address: Buffer,
    ) -> napi::Result<Self> {
        let password = Zeroizing::new(password);
        let encrypted = read_keyfile_bytes(Path::new(&path)).napi()?;
        let plain = decrypt_keyfile_data(&encrypted, Some(&password)).napi()?;
        let addr = address(&bound_address)?;
        let (key, _) = keys::pq_keypair_from_keyfile_data(&plain, Some(addr)).napi()?;
        Ok(Self {
            inner: PqMigrationSigner::new(key, addr),
        })
    }

    #[napi(getter)]
    pub fn address(&self) -> Buffer {
        self.inner.address().to_vec().into()
    }

    #[napi(getter)]
    pub fn bound_address(&self) -> Buffer {
        self.inner.address().to_vec().into()
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn pq_seed(&self) -> Buffer {
        self.inner.key().pq_seed_bytes().as_slice().to_vec().into()
    }

    #[napi(getter)]
    pub fn signature_version(&self) -> u8 {
        keys::PQ_MIGRATION_SIGNATURE_VERSION
    }

    #[napi]
    pub fn p384_rolling_keypair(&self, index: u32) -> NativeP384RollingKeypair {
        NativeP384RollingKeypair {
            inner: self.inner.p384_rolling_keypair(index),
        }
    }

    #[napi]
    pub fn recover_p384_rolling(
        &self,
        expected_commitment: Buffer,
        start_index: Option<u32>,
        max_steps: Option<u32>,
    ) -> NapiResult<Option<NativeP384RollingKeypair>> {
        Ok(self
            .inner
            .recover_p384_rolling(
                commitment32(&expected_commitment)?,
                start_index.unwrap_or(0),
                max_steps.unwrap_or(100_000),
            )
            .map(|inner| NativeP384RollingKeypair { inner }))
    }

    #[napi]
    pub fn sign_p384_rolling(&self, index: u32, payload: Buffer) -> NapiResult<Buffer> {
        let sig = self.inner.sign_p384_rolling(index, &payload).napi()?;
        let mut encoded = Vec::with_capacity(49 + 96 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.extend_from_slice(&sig.next);
        Ok(encoded.into())
    }

    #[napi]
    pub fn sign_p384_transition(
        &self,
        index: u32,
        payload: Buffer,
        next_alg: u8,
        next_hash: Buffer,
    ) -> NapiResult<Buffer> {
        let sig = self
            .inner
            .sign_p384_transition(index, &payload, next_alg, commitment32(&next_hash)?)
            .napi()?;
        let mut encoded = Vec::with_capacity(49 + 96 + 1 + 32);
        encoded.extend_from_slice(&sig.pubkey);
        encoded.extend_from_slice(&sig.sig);
        encoded.push(sig.next_alg);
        encoded.extend_from_slice(&sig.next_hash);
        Ok(encoded.into())
    }

    #[napi]
    pub fn sign_reveal(&self, payload: Buffer) -> NapiResult<Buffer> {
        self.inner.sign_reveal(&payload).napi().map(Into::into)
    }

    #[napi]
    pub fn sign(&self, payload: Buffer) -> NapiResult<Buffer> {
        Ok(self.inner.sign(&payload).napi()?.encode().into())
    }

    #[napi]
    pub fn sign_h160_binding(&self, genesis_hash: Buffer, h160: Buffer) -> NapiResult<Buffer> {
        let genesis = address(&genesis_hash)?;
        let h160 = array::<20>("H160", &h160)?;
        let payload = keys::h160_bind_pq_payload(&genesis, &h160);
        let sig = self
            .inner
            .key()
            .sign_for_address_with_randomness(keys::mapped_evm_account(&h160), &payload, &[0; 32])
            .napi()?;
        Ok(sig.sig.to_vec().into())
    }
}

#[napi]
#[derive(Clone)]
pub struct NativeSlhPqMigrationKeypair {
    inner: SlhPqMigrationKeypair,
}

#[napi]
impl NativeSlhPqMigrationKeypair {
    #[napi(factory)]
    pub fn generate() -> napi::Result<Self> {
        Ok(Self {
            inner: SlhPqMigrationKeypair::generate().napi()?,
        })
    }

    #[napi(factory, js_name = "fromMiniSecret")]
    pub fn from_mini_secret(mini_secret: Buffer) -> napi::Result<Self> {
        Ok(Self {
            inner: SlhPqMigrationKeypair::from_mini_secret(&array("mini secret", &mini_secret)?),
        })
    }

    #[napi(factory, js_name = "fromMnemonic")]
    pub fn from_mnemonic(mnemonic: String, password: Option<String>) -> napi::Result<Self> {
        let mnemonic = Zeroizing::new(mnemonic);
        let password = password.map(Zeroizing::new);
        Ok(Self {
            inner: SlhPqMigrationKeypair::from_mnemonic(
                &mnemonic,
                password.as_deref().map(String::as_str),
            )
            .napi()?,
        })
    }

    #[napi(factory, js_name = "fromPqSeed")]
    pub fn from_pq_seed(seed: Buffer) -> napi::Result<Self> {
        Ok(Self {
            inner: SlhPqMigrationKeypair::from_pq_seed_ref(&array("SLH PQ seed", &seed)?),
        })
    }

    #[napi]
    pub fn load(
        path: String,
        password: String,
        bound_address: Option<Buffer>,
    ) -> NapiResult<NativeLoadedSlhPqKeypair> {
        let password = Zeroizing::new(password);
        let encrypted = read_keyfile_bytes(Path::new(&path)).napi()?;
        let plain = decrypt_keyfile_data(&encrypted, Some(&password)).napi()?;
        let expected = bound_address.as_deref().map(address).transpose()?;
        let (inner, addr) = keys::slh_pq_keypair_from_keyfile_data(&plain, expected).napi()?;
        Ok(NativeLoadedSlhPqKeypair {
            keypair: Self { inner },
            bound_address: addr,
        })
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn pq_seed_bytes(&self) -> Buffer {
        self.inner.pq_seed_bytes().as_slice().to_vec().into()
    }

    #[napi]
    pub fn sign_ec_binding(&self, genesis_hash: Buffer, account: Buffer) -> NapiResult<Buffer> {
        let genesis = address(&genesis_hash)?;
        let account = address(&account)?;
        let sig = self.inner.sign_ec_binding(genesis, account).napi()?;
        if !keys::verify_slh_ec_binding(self.inner.public_key(), genesis, account, &sig) {
            return Err(invalid_arg(
                "local PQ binding signature verification failed",
            ));
        }
        Ok(sig.to_vec().into())
    }

    #[napi]
    pub fn signer(&self, bound_address: Buffer) -> NapiResult<NativeSlhPqMigrationSigner> {
        Ok(NativeSlhPqMigrationSigner {
            inner: SlhPqMigrationSigner::new(self.inner.clone(), address(&bound_address)?),
        })
    }

    #[napi]
    pub fn save(
        &self,
        path: String,
        password: String,
        bound_address: Buffer,
        overwrite: Option<bool>,
    ) -> NapiResult<()> {
        let password = Zeroizing::new(password);
        let plain = keys::slh_pq_keyfile_data(&self.inner, address(&bound_address)?, 42).napi()?;
        let encrypted = encrypt_keyfile_data(&plain, &password).napi()?;
        bittensor_core::keyfiles::write_keyfile_atomic(
            Path::new(&path),
            &encrypted,
            overwrite.unwrap_or(false),
        )
        .napi()
    }
}

#[napi]
pub struct NativeSlhPqMigrationSigner {
    inner: SlhPqMigrationSigner,
}

#[napi]
impl NativeSlhPqMigrationSigner {
    #[napi(factory, js_name = "fromKeyfile")]
    pub fn from_keyfile(
        path: String,
        password: String,
        bound_address: Buffer,
    ) -> napi::Result<Self> {
        let password = Zeroizing::new(password);
        let encrypted = read_keyfile_bytes(Path::new(&path)).napi()?;
        let plain = decrypt_keyfile_data(&encrypted, Some(&password)).napi()?;
        let addr = address(&bound_address)?;
        let (key, _) = keys::slh_pq_keypair_from_keyfile_data(&plain, Some(addr)).napi()?;
        Ok(Self {
            inner: SlhPqMigrationSigner::new(key, addr),
        })
    }

    #[napi(getter)]
    pub fn address(&self) -> Buffer {
        self.inner.address().to_vec().into()
    }

    #[napi(getter)]
    pub fn bound_address(&self) -> Buffer {
        self.inner.address().to_vec().into()
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn signature_version(&self) -> u8 {
        keys::PQ_SLH_MIGRATION_SIGNATURE_VERSION
    }

    #[napi]
    pub fn sign(&self, payload: Buffer) -> NapiResult<Buffer> {
        Ok(self.inner.sign(&payload).napi()?.encode().into())
    }
}

#[napi]
#[derive(Clone)]
pub struct NativeMlDsa44PqMigrationKeypair {
    inner: MlDsa44PqMigrationKeypair,
}

#[napi]
impl NativeMlDsa44PqMigrationKeypair {
    #[napi(factory)]
    pub fn generate() -> napi::Result<Self> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::generate().napi()?,
        })
    }

    #[napi(factory, js_name = "fromMiniSecret")]
    pub fn from_mini_secret(mini_secret: Buffer) -> napi::Result<Self> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::from_mini_secret(&array(
                "mini secret",
                &mini_secret,
            )?),
        })
    }

    #[napi(factory, js_name = "fromMnemonic")]
    pub fn from_mnemonic(mnemonic: String, password: Option<String>) -> napi::Result<Self> {
        let mnemonic = Zeroizing::new(mnemonic);
        let password = password.map(Zeroizing::new);
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::from_mnemonic(
                &mnemonic,
                password.as_deref().map(String::as_str),
            )
            .napi()?,
        })
    }

    #[napi(factory, js_name = "fromPqSeed")]
    pub fn from_pq_seed(seed: Buffer) -> napi::Result<Self> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::from_pq_seed_ref(&array("ML-DSA-44 seed", &seed)?),
        })
    }

    #[napi]
    pub fn load(
        path: String,
        password: String,
        bound_address: Option<Buffer>,
    ) -> NapiResult<NativeLoadedMlDsa44PqKeypair> {
        let password = Zeroizing::new(password);
        let encrypted = read_keyfile_bytes(Path::new(&path)).napi()?;
        let plain = decrypt_keyfile_data(&encrypted, Some(&password)).napi()?;
        let expected = bound_address.as_deref().map(address).transpose()?;
        let (inner, addr) =
            keys::ml_dsa_44_pq_keypair_from_keyfile_data(&plain, expected).napi()?;
        Ok(NativeLoadedMlDsa44PqKeypair {
            keypair: Self { inner },
            bound_address: addr,
        })
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn pq_seed_bytes(&self) -> Buffer {
        self.inner.pq_seed_bytes().as_slice().to_vec().into()
    }

    #[napi]
    pub fn sign_ec_binding(&self, genesis_hash: Buffer, account: Buffer) -> NapiResult<Buffer> {
        let genesis = address(&genesis_hash)?;
        let account = address(&account)?;
        let sig = self.inner.sign_sudo_binding(genesis, account).napi()?;
        if !keys::verify_ml_dsa_44_sudo_binding(self.inner.public_key(), genesis, account, &sig) {
            return Err(invalid_arg(
                "local ML-DSA-44 binding signature verification failed",
            ));
        }
        Ok(sig.to_vec().into())
    }

    #[napi]
    pub fn signer(&self, bound_address: Buffer) -> NapiResult<NativeMlDsa44PqMigrationSigner> {
        Ok(NativeMlDsa44PqMigrationSigner {
            inner: MlDsa44PqMigrationSigner::new(self.inner.clone(), address(&bound_address)?),
        })
    }

    #[napi]
    pub fn save(
        &self,
        path: String,
        password: String,
        bound_address: Buffer,
        overwrite: Option<bool>,
    ) -> NapiResult<()> {
        let password = Zeroizing::new(password);
        let plain =
            keys::ml_dsa_44_pq_keyfile_data(&self.inner, address(&bound_address)?, 42).napi()?;
        let encrypted = encrypt_keyfile_data(&plain, &password).napi()?;
        bittensor_core::keyfiles::write_keyfile_atomic(
            Path::new(&path),
            &encrypted,
            overwrite.unwrap_or(false),
        )
        .napi()
    }
}

#[napi]
pub struct NativeMlDsa44PqMigrationSigner {
    inner: MlDsa44PqMigrationSigner,
}

#[napi]
impl NativeMlDsa44PqMigrationSigner {
    #[napi(factory, js_name = "fromKeyfile")]
    pub fn from_keyfile(
        path: String,
        password: String,
        bound_address: Buffer,
    ) -> napi::Result<Self> {
        let password = Zeroizing::new(password);
        let encrypted = read_keyfile_bytes(Path::new(&path)).napi()?;
        let plain = decrypt_keyfile_data(&encrypted, Some(&password)).napi()?;
        let addr = address(&bound_address)?;
        let (key, _) = keys::ml_dsa_44_pq_keypair_from_keyfile_data(&plain, Some(addr)).napi()?;
        Ok(Self {
            inner: MlDsa44PqMigrationSigner::new(key, addr),
        })
    }

    #[napi(getter)]
    pub fn address(&self) -> Buffer {
        self.inner.address().to_vec().into()
    }

    #[napi(getter)]
    pub fn bound_address(&self) -> Buffer {
        self.inner.address().to_vec().into()
    }

    #[napi(getter)]
    pub fn public_key(&self) -> Buffer {
        self.inner.public_key().to_vec().into()
    }

    #[napi(getter)]
    pub fn signature_version(&self) -> u8 {
        keys::PQ_ML_DSA_44_SIGNATURE_VERSION
    }

    #[napi]
    pub fn sign(&self, payload: Buffer) -> NapiResult<Buffer> {
        Ok(self.inner.sign(&payload).napi()?.encode().into())
    }
}

#[napi(js_name = "pqMigrationSignatureVersion")]
pub fn pq_migration_signature_version() -> u8 {
    keys::PQ_MIGRATION_SIGNATURE_VERSION
}

#[napi(js_name = "pqSlhMigrationSignatureVersion")]
pub fn pq_slh_migration_signature_version() -> u8 {
    keys::PQ_SLH_MIGRATION_SIGNATURE_VERSION
}

#[napi(js_name = "pqMlDsa44SignatureVersion")]
pub fn pq_ml_dsa_44_signature_version() -> u8 {
    keys::PQ_ML_DSA_44_SIGNATURE_VERSION
}

#[napi(js_name = "verifyPqTransaction")]
pub fn verify_pq_transaction(public_key: Buffer, payload: Buffer, signature: Buffer) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_PUBLIC_KEY_LEN], _> = public_key.as_ref().try_into()
    else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_SIGNATURE_LEN], _> = signature.as_ref().try_into()
    else {
        return false;
    };
    keys::verify_pq_transaction(public_key, &payload, signature)
}

#[napi(js_name = "verifySlhPqTransaction")]
pub fn verify_slh_pq_transaction(public_key: Buffer, payload: Buffer, signature: Buffer) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_SLH_PUBLIC_KEY_LEN], _> =
        public_key.as_ref().try_into()
    else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_SLH_SIGNATURE_LEN], _> = signature.as_ref().try_into()
    else {
        return false;
    };
    keys::verify_slh_pq_transaction(public_key, &payload, signature)
}

#[napi(js_name = "verifyMlDsa44PqTransaction")]
pub fn verify_ml_dsa_44_pq_transaction(
    public_key: Buffer,
    payload: Buffer,
    signature: Buffer,
) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_ML_DSA_44_PUBLIC_KEY_LEN], _> =
        public_key.as_ref().try_into()
    else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_ML_DSA_44_SIGNATURE_LEN], _> =
        signature.as_ref().try_into()
    else {
        return false;
    };
    keys::verify_ml_dsa_44_pq_transaction(public_key, &payload, signature)
}

#[napi(js_name = "verifyP384RollingSignature")]
pub fn verify_p384_rolling_signature(
    public_key: Buffer,
    signature: Buffer,
    payload: Buffer,
    next: Buffer,
) -> bool {
    let (Ok(pk), Ok(sig), Ok(next)) = (
        public_key.as_ref().try_into(),
        signature.as_ref().try_into(),
        next.as_ref().try_into(),
    ) else {
        return false;
    };
    keys::verify_p384_rolling_signature(pk, sig, &payload, next)
}

#[napi(js_name = "verifyP384TransitionSignature")]
pub fn verify_p384_transition_signature(
    public_key: Buffer,
    signature: Buffer,
    payload: Buffer,
    next_alg: u8,
    next_hash: Buffer,
) -> bool {
    let (Ok(pk), Ok(sig), Ok(next_hash)) = (
        public_key.as_ref().try_into(),
        signature.as_ref().try_into(),
        next_hash.as_ref().try_into(),
    ) else {
        return false;
    };
    keys::verify_p384_transition_signature(pk, sig, &payload, next_alg, next_hash)
}

#[napi(js_name = "miniSecretFromMnemonic")]
pub fn mini_secret_from_mnemonic(mnemonic: String, password: Option<String>) -> NapiResult<Buffer> {
    let secret = core_mini_secret_from_mnemonic(&mnemonic, password.as_deref()).napi()?;
    Ok(secret.as_slice().to_vec().into())
}

#[napi(js_name = "derivePqSeed")]
pub fn derive_pq_seed(mini_secret: Buffer) -> NapiResult<Buffer> {
    Ok(keys::derive_pq_seed(&array("mini secret", &mini_secret)?)
        .as_slice()
        .to_vec()
        .into())
}

#[napi(js_name = "deriveSlhPqSeed")]
pub fn derive_slh_pq_seed(mini_secret: Buffer) -> NapiResult<Buffer> {
    Ok(
        keys::derive_slh_pq_seed(&array("mini secret", &mini_secret)?)
            .as_slice()
            .to_vec()
            .into(),
    )
}

#[napi(js_name = "deriveMlDsa44Seed")]
pub fn derive_ml_dsa_44_seed(mini_secret: Buffer) -> NapiResult<Buffer> {
    Ok(
        keys::derive_ml_dsa_44_seed(&array("mini secret", &mini_secret)?)
            .as_slice()
            .to_vec()
            .into(),
    )
}

#[napi(js_name = "deriveSubstrateSuriAddress")]
pub fn derive_substrate_suri_address(
    mnemonic: String,
    password: Option<String>,
    suri_path: Option<String>,
    classical_scheme: Option<u8>,
) -> NapiResult<Buffer> {
    let mnemonic = Zeroizing::new(mnemonic);
    let password = password.map(Zeroizing::new);
    keys::derive_substrate_suri_address(
        &mnemonic,
        password.as_deref().map(String::as_str),
        suri_path.as_deref().unwrap_or(""),
        classical_scheme.unwrap_or(0),
    )
    .map(|addr| addr.to_vec().into())
    .napi()
}

#[napi(js_name = "deriveSubstrateSuriPqSeed")]
pub fn derive_substrate_suri_pq_seed(
    mnemonic: String,
    password: Option<String>,
    suri_path: Option<String>,
    classical_scheme: Option<u8>,
) -> NapiResult<Buffer> {
    let mnemonic = Zeroizing::new(mnemonic);
    let password = password.map(Zeroizing::new);
    let seed = keys::derive_substrate_suri_pq_seed(
        &mnemonic,
        password.as_deref().map(String::as_str),
        suri_path.as_deref().unwrap_or(""),
        classical_scheme.unwrap_or(0),
    )
    .napi()?;
    Ok(seed.as_slice().to_vec().into())
}

#[napi(js_name = "bip39SeedFromMnemonic")]
pub fn bip39_seed_from_mnemonic(phrase: String, passphrase: Option<String>) -> NapiResult<Buffer> {
    let phrase = Zeroizing::new(phrase);
    let passphrase = passphrase.map(Zeroizing::new);
    let seed = keys::bip39_seed_from_mnemonic(
        &phrase,
        passphrase.as_deref().map(String::as_str).unwrap_or(""),
    )
    .napi()?;
    Ok(seed.as_slice().to_vec().into())
}

#[napi(js_name = "parseBip32Path")]
pub fn parse_bip32_path(path: String) -> NapiResult<Vec<u32>> {
    keys::parse_bip32_path(&path).napi()
}

#[napi(js_name = "ledgerPath")]
pub fn ledger_path(account: Option<u32>, index: Option<u32>) -> NapiResult<Vec<u32>> {
    keys::ledger_path(account.unwrap_or(0), index.unwrap_or(0))
        .map(|p| p.to_vec())
        .napi()
}

#[napi(js_name = "defaultEvmPath")]
pub fn default_evm_path(index: Option<u32>) -> NapiResult<Vec<u32>> {
    keys::default_evm_path(index.unwrap_or(0))
        .map(|p| p.to_vec())
        .napi()
}

#[napi(js_name = "deriveLedgerAddress")]
pub fn derive_ledger_address(seed: Buffer, path: Vec<u32>) -> NapiResult<Buffer> {
    keys::derive_ledger_address(&array("BIP39 seed", &seed)?, &path)
        .map(|addr| addr.to_vec().into())
        .napi()
}

#[napi(js_name = "deriveEvmAddress")]
pub fn derive_evm_address(seed: Buffer, path: Vec<u32>) -> NapiResult<Buffer> {
    keys::derive_evm_address(&array("BIP39 seed", &seed)?, &path)
        .map(|addr| addr.to_vec().into())
        .napi()
}

#[napi(js_name = "deriveLedgerPqSeed")]
pub fn derive_ledger_pq_seed(seed: Buffer, path: Vec<u32>) -> NapiResult<Buffer> {
    let out = keys::derive_ledger_pq_seed(&array("BIP39 seed", &seed)?, &path).napi()?;
    Ok(out.as_slice().to_vec().into())
}

#[napi(js_name = "deriveEvmPqSeed")]
pub fn derive_evm_pq_seed(seed: Buffer, path: Vec<u32>) -> NapiResult<Buffer> {
    let out = keys::derive_evm_pq_seed(&array("BIP39 seed", &seed)?, &path).napi()?;
    Ok(out.as_slice().to_vec().into())
}

#[napi(js_name = "deriveLedgerHashedV1Seed")]
pub fn derive_ledger_hashed_v1_seed(seed: Buffer, path: Vec<u32>) -> NapiResult<Buffer> {
    let out = keys::derive_ledger_hashed_v1_seed(&array("BIP39 seed", &seed)?, &path).napi()?;
    Ok(out.as_slice().to_vec().into())
}

#[napi(js_name = "deriveEvmHashedV1Seed")]
pub fn derive_evm_hashed_v1_seed(seed: Buffer, path: Vec<u32>) -> NapiResult<Buffer> {
    let out = keys::derive_evm_hashed_v1_seed(&array("BIP39 seed", &seed)?, &path).napi()?;
    Ok(out.as_slice().to_vec().into())
}

pub struct ProveMigrationTask {
    work: Option<Box<dyn FnOnce() -> Result<Vec<u8>, bittensor_core::CoreError> + Send>>,
}

impl Task for ProveMigrationTask {
    type Output = Vec<u8>;
    type JsValue = Buffer;

    fn compute(&mut self) -> napi::Result<Self::Output> {
        let work = self
            .work
            .take()
            .ok_or_else(|| invalid_arg("proving task already ran"))?;
        work().napi()
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> napi::Result<Self::JsValue> {
        Ok(output.into())
    }
}

#[cfg(not(feature = "pq-prover"))]
fn pq_prover_unavailable_task(name: &'static str) -> ProveMigrationTask {
    ProveMigrationTask {
        work: Some(Box::new(move || {
            Err(bittensor_core::CoreError::Crypto(format!(
                "PQ migration proving ({name}) is unavailable on this platform (built without the pq-prover feature); check pqProverEnabled() before calling."
            )))
        })),
    }
}

#[cfg(not(feature = "pq-prover"))]
fn pq_prover_unavailable(name: &'static str) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    Ok(AsyncTask::new(pq_prover_unavailable_task(name)))
}

#[napi(js_name = "migrateProof")]
pub fn migrate_proof(
    mini_secret: Buffer,
    pq_public: Buffer,
    key_alg: u8,
    genesis_hash: Buffer,
    classical_scheme: Option<u8>,
) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    #[cfg(feature = "pq-prover")]
    {
        let mini_secret = Zeroizing::new(array::<32>("mini secret", &mini_secret)?);
        let pq_public = pq_public.to_vec();
        let genesis = address(&genesis_hash)?;
        let scheme = classical_scheme.unwrap_or(0);
        Ok(AsyncTask::new(ProveMigrationTask {
            work: Some(Box::new(move || {
                bittensor_core::pq_prover::prove_mini_secret_with_scheme(
                    &mini_secret,
                    key_alg,
                    &pq_public,
                    genesis,
                    scheme,
                )
            })),
        }))
    }
    #[cfg(not(feature = "pq-prover"))]
    {
        let _ = (
            mini_secret,
            pq_public,
            key_alg,
            genesis_hash,
            classical_scheme,
        );
        pq_prover_unavailable("migrateProof")
    }
}

#[napi(js_name = "proveMnemonicMigration")]
#[allow(clippy::too_many_arguments)]
pub fn prove_mnemonic_migration(
    mnemonic: String,
    pq_public: Buffer,
    key_alg: u8,
    genesis_hash: Buffer,
    password: Option<String>,
    suri_path: Option<String>,
    expected_address: Option<Buffer>,
    classical_scheme: Option<u8>,
) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    #[cfg(feature = "pq-prover")]
    {
        let mnemonic = Zeroizing::new(mnemonic);
        let password = Zeroizing::new(password.unwrap_or_default());
        let suri_path = suri_path.unwrap_or_default();
        let expected = expected_address.as_deref().map(address).transpose()?;
        let pq_public = pq_public.to_vec();
        let genesis = address(&genesis_hash)?;
        let scheme = classical_scheme.unwrap_or(0);
        Ok(AsyncTask::new(ProveMigrationTask {
            work: Some(Box::new(move || {
                bittensor_core::pq_prover::prove_substrate_mnemonic_migration(
                    &mnemonic, &password, &suri_path, expected, key_alg, &pq_public, genesis,
                    scheme,
                )
            })),
        }))
    }
    #[cfg(not(feature = "pq-prover"))]
    {
        let _mnemonic = Zeroizing::new(mnemonic);
        let _password = password.map(Zeroizing::new);
        let _ = (
            pq_public,
            key_alg,
            genesis_hash,
            suri_path,
            expected_address,
            classical_scheme,
        );
        pq_prover_unavailable("proveMnemonicMigration")
    }
}

#[napi(js_name = "proveLedgerMigration")]
pub fn prove_ledger_migration(
    seed: Buffer,
    path: Vec<u32>,
    addr: Buffer,
    pq_public: Buffer,
    key_alg: u8,
    genesis_hash: Buffer,
) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    #[cfg(feature = "pq-prover")]
    {
        let seed = Zeroizing::new(array::<64>("BIP39 seed", &seed)?);
        let addr = address(&addr)?;
        let pq_public = pq_public.to_vec();
        let genesis = address(&genesis_hash)?;
        Ok(AsyncTask::new(ProveMigrationTask {
            work: Some(Box::new(move || {
                bittensor_core::pq_prover::prove_ledger_migration(
                    &seed, &path, addr, key_alg, &pq_public, genesis,
                )
            })),
        }))
    }
    #[cfg(not(feature = "pq-prover"))]
    {
        let _ = (seed, path, addr, pq_public, key_alg, genesis_hash);
        pq_prover_unavailable("proveLedgerMigration")
    }
}

#[napi(js_name = "proveEvmMigration")]
pub fn prove_evm_migration(
    seed: Buffer,
    path: Vec<u32>,
    addr: Buffer,
    pq_public: Buffer,
    key_alg: u8,
    genesis_hash: Buffer,
) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    #[cfg(feature = "pq-prover")]
    {
        let seed = Zeroizing::new(array::<64>("BIP39 seed", &seed)?);
        let addr = array::<20>("H160 address", &addr)?;
        let pq_public = pq_public.to_vec();
        let genesis = address(&genesis_hash)?;
        Ok(AsyncTask::new(ProveMigrationTask {
            work: Some(Box::new(move || {
                bittensor_core::pq_prover::prove_evm_migration(
                    &seed, &path, addr, key_alg, &pq_public, genesis,
                )
            })),
        }))
    }
    #[cfg(not(feature = "pq-prover"))]
    {
        let _ = (seed, path, addr, pq_public, key_alg, genesis_hash);
        pq_prover_unavailable("proveEvmMigration")
    }
}

#[napi(js_name = "proveLedgerMnemonicMigration")]
pub fn prove_ledger_mnemonic_migration(
    mnemonic: String,
    path: Vec<u32>,
    addr: Buffer,
    pq_public: Buffer,
    key_alg: u8,
    genesis_hash: Buffer,
    passphrase: Option<String>,
) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    #[cfg(feature = "pq-prover")]
    {
        let mnemonic = Zeroizing::new(mnemonic);
        let passphrase = Zeroizing::new(passphrase.unwrap_or_default());
        let addr = address(&addr)?;
        let pq_public = pq_public.to_vec();
        let genesis = address(&genesis_hash)?;
        Ok(AsyncTask::new(ProveMigrationTask {
            work: Some(Box::new(move || {
                bittensor_core::pq_prover::prove_ledger_mnemonic_migration(
                    &mnemonic,
                    &passphrase,
                    &path,
                    addr,
                    key_alg,
                    &pq_public,
                    genesis,
                )
            })),
        }))
    }
    #[cfg(not(feature = "pq-prover"))]
    {
        let _mnemonic = Zeroizing::new(mnemonic);
        let _passphrase = passphrase.map(Zeroizing::new);
        let _ = (path, addr, pq_public, key_alg, genesis_hash);
        pq_prover_unavailable("proveLedgerMnemonicMigration")
    }
}

#[napi(js_name = "proveEvmMnemonicMigration")]
pub fn prove_evm_mnemonic_migration(
    mnemonic: String,
    path: Vec<u32>,
    addr: Buffer,
    pq_public: Buffer,
    key_alg: u8,
    genesis_hash: Buffer,
    passphrase: Option<String>,
) -> NapiResult<AsyncTask<ProveMigrationTask>> {
    #[cfg(feature = "pq-prover")]
    {
        let mnemonic = Zeroizing::new(mnemonic);
        let passphrase = Zeroizing::new(passphrase.unwrap_or_default());
        let addr = array::<20>("H160 address", &addr)?;
        let pq_public = pq_public.to_vec();
        let genesis = address(&genesis_hash)?;
        Ok(AsyncTask::new(ProveMigrationTask {
            work: Some(Box::new(move || {
                bittensor_core::pq_prover::prove_evm_mnemonic_migration(
                    &mnemonic,
                    &passphrase,
                    &path,
                    addr,
                    key_alg,
                    &pq_public,
                    genesis,
                )
            })),
        }))
    }
    #[cfg(not(feature = "pq-prover"))]
    {
        let _mnemonic = Zeroizing::new(mnemonic);
        let _passphrase = passphrase.map(Zeroizing::new);
        let _ = (path, addr, pq_public, key_alg, genesis_hash);
        pq_prover_unavailable("proveEvmMnemonicMigration")
    }
}

#[cfg(all(test, not(feature = "pq-prover")))]
mod tests {
    use super::*;

    #[test]
    fn unavailable_pq_prover_returns_crypto_error() {
        let mut task = pq_prover_unavailable_task("migrateProof");
        match task.compute() {
            Ok(_) => panic!("stub task must reject when pq-prover is disabled"),
            Err(err) => {
                assert!(
                    err.reason.contains("[BITTENSOR_CORE:CRYPTO]"),
                    "unexpected error: {}",
                    err.reason
                );
                assert!(
                    err.reason.contains("migrateProof"),
                    "expected function name in error: {}",
                    err.reason
                );
            }
        }
    }
}
