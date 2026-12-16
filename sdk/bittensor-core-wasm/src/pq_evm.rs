//! Portable WASM bindings for EVM/PQ account derivation and H160 binding.

use bittensor_core::keys::{self, EvmPqDerivation};
use js_sys::{Object, Uint8Array};
use wasm_bindgen::prelude::*;

use crate::errors::{to_js_err, value_err};
use crate::pq_migration::PqMigrationKeypair;
use crate::values::set_own;

fn array<const N: usize>(name: &str, bytes: &[u8]) -> Result<[u8; N], JsValue> {
    bytes
        .try_into()
        .map_err(|_| value_err(format!("{name} must be {N} bytes")))
}

fn derivation_to_js(value: EvmPqDerivation) -> Result<JsValue, JsValue> {
    let out = Object::new();
    set_own(
        &out,
        "h160",
        &Uint8Array::from(value.h160.as_slice()).into(),
    )?;
    set_own(
        &out,
        "mappedAccount",
        &Uint8Array::from(value.mapped_account.as_slice()).into(),
    )?;
    set_own(
        &out,
        "pqPublic",
        &Uint8Array::from(value.pq_public.as_slice()).into(),
    )?;
    set_own(
        &out,
        "ethSignature",
        &Uint8Array::from(value.eth_signature.as_slice()).into(),
    )?;
    set_own(
        &out,
        "pqSignature",
        &Uint8Array::from(value.pq_signature.as_slice()).into(),
    )?;
    Ok(out.into())
}

#[wasm_bindgen(js_name = evmBindFromMnemonic)]
pub fn evm_bind_from_mnemonic(
    mnemonic: &str,
    genesis_hash: &[u8],
    path: Option<String>,
    passphrase: Option<String>,
) -> Result<JsValue, JsValue> {
    let derived = keys::derive_h160_bind(
        mnemonic,
        passphrase.as_deref(),
        path.as_deref().unwrap_or(keys::DEFAULT_ETH_PATH),
        &array("genesisHash", genesis_hash)?,
    )
    .map_err(to_js_err)?;
    derivation_to_js(derived)
}

#[wasm_bindgen(js_name = evmBindFromPrivateKey)]
pub fn evm_bind_from_private_key(
    private_key: &[u8],
    pq_key: &PqMigrationKeypair,
    genesis_hash: &[u8],
) -> Result<JsValue, JsValue> {
    let derived = keys::derive_h160_bind_from_private_key(
        private_key,
        &pq_key.inner,
        &array("genesisHash", genesis_hash)?,
    )
    .map_err(to_js_err)?;
    derivation_to_js(derived)
}

#[wasm_bindgen(js_name = evmPqKeyFromMnemonic)]
pub fn evm_pq_key_from_mnemonic(
    mnemonic: &str,
    path: Option<String>,
    passphrase: Option<String>,
) -> Result<PqMigrationKeypair, JsValue> {
    let seed = keys::bip39_seed_from_mnemonic(mnemonic, passphrase.as_deref().unwrap_or(""))
        .map_err(to_js_err)?;
    let path =
        keys::path_numbers(path.as_deref().unwrap_or(keys::DEFAULT_ETH_PATH)).map_err(to_js_err)?;
    let inner = keys::evm_pq_keypair(&seed, &path).map_err(to_js_err)?;
    Ok(PqMigrationKeypair { inner })
}

#[wasm_bindgen(js_name = evmCommitmentBindMessage)]
pub fn evm_commitment_bind_message(
    genesis_hash: &[u8],
    address: &[u8],
    alg: u8,
    commitment: &[u8],
) -> Result<Vec<u8>, JsValue> {
    keys::evm_commitment_bind_message(
        &array("genesisHash", genesis_hash)?,
        &array("address", address)?,
        alg,
        &array("commitment", commitment)?,
    )
    .map(String::into_bytes)
    .map_err(to_js_err)
}

#[wasm_bindgen(js_name = evmCommitmentSignatureFromPrivateKey)]
pub fn evm_commitment_signature_from_private_key(
    private_key: &[u8],
    genesis_hash: &[u8],
    address: &[u8],
    public_key: &[u8],
    key_alg: Option<u8>,
) -> Result<Vec<u8>, JsValue> {
    keys::evm_commitment_signature_from_private_key(
        private_key,
        &array("genesisHash", genesis_hash)?,
        &array("address", address)?,
        public_key,
        key_alg.unwrap_or(1),
    )
    .map(|sig| sig.to_vec())
    .map_err(to_js_err)
}

#[wasm_bindgen(js_name = evmH160FromPrivateKey)]
pub fn evm_h160_from_private_key(private_key: &[u8]) -> Result<Vec<u8>, JsValue> {
    keys::h160_from_private_key(private_key)
        .map(|addr| addr.to_vec())
        .map_err(to_js_err)
}

#[wasm_bindgen(js_name = evmH160FromPublicKey)]
pub fn evm_h160_from_public_key(public_key: &[u8]) -> Result<Vec<u8>, JsValue> {
    keys::h160_from_compressed_public(public_key)
        .map(|addr| addr.to_vec())
        .map_err(to_js_err)
}

#[wasm_bindgen(js_name = evmMappedAccount)]
pub fn evm_mapped_account(address: &[u8]) -> Result<Vec<u8>, JsValue> {
    Ok(keys::mapped_evm_account(&array("address", address)?).to_vec())
}

#[wasm_bindgen(js_name = evmBindMessage)]
pub fn evm_bind_message(
    genesis_hash: &[u8],
    address: &[u8],
    pq_public: &[u8],
) -> Result<String, JsValue> {
    Ok(keys::h160_bind_message(
        &array("genesisHash", genesis_hash)?,
        &array("address", address)?,
        pq_public,
    ))
}

#[wasm_bindgen(js_name = evmPath)]
pub fn evm_path(index: u32) -> String {
    keys::eth_path(index)
}
