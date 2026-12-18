//! Thin forwarding bindings for EVM/PQ account derivation and H160 binding.

use bittensor_core::keys::{self, EvmPqDerivation};
use napi::bindgen_prelude::Buffer;
use napi_derive::napi;

use crate::errors::{invalid_arg, CoreResultExt, NapiResult};
use crate::pq_migration::NativePqMigrationKeypair;

fn array<const N: usize>(name: &str, bytes: &[u8]) -> NapiResult<[u8; N]> {
    bytes
        .try_into()
        .map_err(|_| invalid_arg(format!("{name} must be {N} bytes")))
}

#[napi(object)]
pub struct NativeEvmPqDerivation {
    pub h160: Buffer,
    pub mapped_account: Buffer,
    pub pq_public: Buffer,
    pub eth_signature: Buffer,
    pub pq_signature: Buffer,
}

impl From<EvmPqDerivation> for NativeEvmPqDerivation {
    fn from(value: EvmPqDerivation) -> Self {
        Self {
            h160: value.h160.to_vec().into(),
            mapped_account: value.mapped_account.to_vec().into(),
            pq_public: value.pq_public.to_vec().into(),
            eth_signature: value.eth_signature.to_vec().into(),
            pq_signature: value.pq_signature.to_vec().into(),
        }
    }
}

#[napi(js_name = "evmBindFromMnemonic")]
pub fn evm_bind_from_mnemonic(
    mnemonic: String,
    genesis_hash: Buffer,
    path: Option<String>,
    passphrase: Option<String>,
) -> NapiResult<NativeEvmPqDerivation> {
    keys::derive_h160_bind(
        &mnemonic,
        passphrase.as_deref(),
        path.as_deref().unwrap_or(keys::DEFAULT_ETH_PATH),
        &array("genesisHash", &genesis_hash)?,
    )
    .map(Into::into)
    .napi()
}

#[napi(js_name = "evmBindFromPrivateKey")]
pub fn evm_bind_from_private_key(
    private_key: Buffer,
    pq_key: &NativePqMigrationKeypair,
    genesis_hash: Buffer,
) -> NapiResult<NativeEvmPqDerivation> {
    keys::derive_h160_bind_from_private_key(
        &private_key,
        &pq_key.inner,
        &array("genesisHash", &genesis_hash)?,
    )
    .map(Into::into)
    .napi()
}

#[napi(js_name = "evmPqKeyFromMnemonic")]
pub fn evm_pq_key_from_mnemonic(
    mnemonic: String,
    path: Option<String>,
    passphrase: Option<String>,
) -> NapiResult<NativePqMigrationKeypair> {
    let seed =
        keys::bip39_seed_from_mnemonic(&mnemonic, passphrase.as_deref().unwrap_or("")).napi()?;
    let path = keys::path_numbers(path.as_deref().unwrap_or(keys::DEFAULT_ETH_PATH)).napi()?;
    let inner = keys::evm_pq_keypair(&seed, &path).napi()?;
    Ok(NativePqMigrationKeypair { inner })
}

#[napi(js_name = "evmPrivateKeyFromMnemonic")]
pub fn evm_private_key_from_mnemonic(
    mnemonic: String,
    path: Option<String>,
    passphrase: Option<String>,
) -> NapiResult<Buffer> {
    let secret = keys::evm_private_key_from_mnemonic(
        &mnemonic,
        passphrase.as_deref(),
        path.as_deref().unwrap_or(keys::DEFAULT_ETH_PATH),
    )
    .napi()?;
    Ok(secret.as_slice().to_vec().into())
}

#[napi(js_name = "evmCommitmentBindMessage")]
pub fn evm_commitment_bind_message(
    genesis_hash: Buffer,
    address: Buffer,
    alg: u8,
    commitment: Buffer,
) -> NapiResult<Buffer> {
    let message = keys::evm_commitment_bind_message(
        &array("genesisHash", &genesis_hash)?,
        &array("address", &address)?,
        alg,
        &array("commitment", &commitment)?,
    )
    .napi()?;
    Ok(message.into_bytes().into())
}

#[napi(js_name = "evmCommitmentSignatureFromPrivateKey")]
pub fn evm_commitment_signature_from_private_key(
    private_key: Buffer,
    genesis_hash: Buffer,
    address: Buffer,
    public_key: Buffer,
    key_alg: Option<u8>,
) -> NapiResult<Buffer> {
    let sig = keys::evm_commitment_signature_from_private_key(
        &private_key,
        &array("genesisHash", &genesis_hash)?,
        &array("address", &address)?,
        &public_key,
        key_alg.unwrap_or(1),
    )
    .napi()?;
    Ok(sig.to_vec().into())
}

#[napi(js_name = "evmH160FromPrivateKey")]
pub fn evm_h160_from_private_key(private_key: Buffer) -> NapiResult<Buffer> {
    keys::h160_from_private_key(&private_key)
        .napi()
        .map(|addr| addr.to_vec().into())
}

#[napi(js_name = "evmH160FromPublicKey")]
pub fn evm_h160_from_public_key(public_key: Buffer) -> NapiResult<Buffer> {
    keys::h160_from_compressed_public(&public_key)
        .napi()
        .map(|addr| addr.to_vec().into())
}

#[napi(js_name = "evmMappedAccount")]
pub fn evm_mapped_account(address: Buffer) -> NapiResult<Buffer> {
    Ok(keys::mapped_evm_account(&array("address", &address)?)
        .to_vec()
        .into())
}

#[napi(js_name = "evmBindMessage")]
pub fn evm_bind_message(
    genesis_hash: Buffer,
    address: Buffer,
    pq_public: Buffer,
) -> NapiResult<String> {
    Ok(keys::h160_bind_message(
        &array("genesisHash", &genesis_hash)?,
        &array("address", &address)?,
        &pq_public,
    ))
}

#[napi(js_name = "evmPath")]
pub fn evm_path(index: u32) -> String {
    keys::eth_path(index)
}
