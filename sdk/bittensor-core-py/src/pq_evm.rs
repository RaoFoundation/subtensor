//! Thin forwarding bindings; all EVM/PQ cryptographic work lives in Rust core.

use bittensor_core::keys::{self, EvmPqDerivation};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyModule};
use sp_core::Pair;

use crate::errors::to_py_err;

fn genesis(bytes: &[u8]) -> PyResult<[u8; 32]> {
    bytes
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("genesis must be 32 bytes"))
}

fn result<'py>(py: Python<'py>, value: EvmPqDerivation) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("h160", PyBytes::new(py, &value.h160))?;
    out.set_item("mapped_account", PyBytes::new(py, &value.mapped_account))?;
    out.set_item("pq_public", PyBytes::new(py, &value.pq_public))?;
    out.set_item("eth_signature", PyBytes::new(py, &value.eth_signature))?;
    out.set_item("pq_signature", PyBytes::new(py, &value.pq_signature))?;
    Ok(out)
}

#[pyfunction]
#[pyo3(signature = (mnemonic, genesis_hash, path=None, passphrase=None))]
fn evm_bind_from_mnemonic<'py>(
    py: Python<'py>,
    mnemonic: &str,
    genesis_hash: &[u8],
    path: Option<&str>,
    passphrase: Option<&str>,
) -> PyResult<Bound<'py, PyDict>> {
    result(
        py,
        keys::derive_h160_bind(
            mnemonic,
            passphrase,
            path.unwrap_or(keys::DEFAULT_ETH_PATH),
            &genesis(genesis_hash)?,
        )
        .map_err(to_py_err)?,
    )
}

#[pyfunction]
fn evm_bind_from_private_key<'py>(
    py: Python<'py>,
    private_key: &[u8],
    pq_key: &super::pq_migration::PqMigrationKeypairPy,
    genesis_hash: &[u8],
) -> PyResult<Bound<'py, PyDict>> {
    result(
        py,
        keys::derive_h160_bind_from_private_key(
            private_key,
            &pq_key.inner,
            &genesis(genesis_hash)?,
        )
        .map_err(to_py_err)?,
    )
}

#[pyfunction]
#[pyo3(signature = (mnemonic, path=None, passphrase=None))]
fn evm_pq_key_from_mnemonic(
    mnemonic: &str,
    path: Option<&str>,
    passphrase: Option<&str>,
) -> PyResult<super::pq_migration::PqMigrationKeypairPy> {
    let seed =
        keys::bip39_seed_from_mnemonic(mnemonic, passphrase.unwrap_or("")).map_err(to_py_err)?;
    let path = keys::path_numbers(path.unwrap_or(keys::DEFAULT_ETH_PATH)).map_err(to_py_err)?;
    let key = keys::evm_pq_keypair(&seed, &path).map_err(to_py_err)?;
    Ok(super::pq_migration::PqMigrationKeypairPy { inner: key })
}

#[pyfunction]
#[pyo3(signature = (mnemonic, path=None, passphrase=None))]
fn evm_private_key_from_mnemonic(
    mnemonic: &str,
    path: Option<&str>,
    passphrase: Option<&str>,
) -> PyResult<[u8; 32]> {
    let secret = keys::evm_private_key_from_mnemonic(
        mnemonic,
        passphrase,
        path.unwrap_or(keys::DEFAULT_ETH_PATH),
    )
    .map_err(to_py_err)?;
    Ok(*secret)
}

#[pyfunction]
fn evm_commitment_bind_message<'py>(
    py: Python<'py>,
    genesis_hash: &[u8],
    address: &[u8],
    alg: u8,
    commitment: &[u8],
) -> PyResult<Bound<'py, PyBytes>> {
    let address: &[u8; 20] = address
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("H160 address must be 20 bytes"))?;
    let commitment: &[u8; 32] = commitment
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("commitment must be 32 bytes"))?;
    let message =
        keys::evm_commitment_bind_message(&genesis(genesis_hash)?, address, alg, commitment)
            .map_err(to_py_err)?;
    Ok(PyBytes::new(py, message.as_bytes()))
}

#[pyfunction]
#[pyo3(signature = (private_key, genesis_hash, address, public, key_alg=1))]
fn evm_commitment_signature_from_private_key<'py>(
    py: Python<'py>,
    private_key: &[u8],
    genesis_hash: &[u8],
    address: &[u8],
    public: &[u8],
    key_alg: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    if key_alg > keys::KEY_ALG_ML_DSA_65
        || (key_alg == keys::KEY_ALG_ML_DSA_65 && public.len() != 1952)
        || (key_alg == keys::KEY_ALG_P384_ROLLING && public.len() != 49)
    {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "unsupported key algorithm or invalid public key length",
        ));
    }
    let private: &[u8; 32] = private_key.try_into().map_err(|_| {
        pyo3::exceptions::PyValueError::new_err("private key must be exactly 32 bytes")
    })?;
    let address: &[u8; 20] = address
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("H160 address must be 20 bytes"))?;
    let pair = sp_core::ecdsa::Pair::from_seed_slice(private)
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("invalid secp256k1 private key"))?;
    if keys::h160_from_ecdsa_public(&pair.public()).map_err(to_py_err)? != *address {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "private key does not match H160 address",
        ));
    }
    let message = keys::commitment_bind_message(&genesis(genesis_hash)?, address, key_alg, public)
        .map_err(to_py_err)?;
    let sig = keys::sign_ethereum_message(&pair, &message);
    Ok(PyBytes::new(py, &sig))
}

#[pyfunction]
fn evm_h160_from_private_key(private_key: &[u8]) -> PyResult<[u8; 20]> {
    keys::h160_from_private_key(private_key).map_err(to_py_err)
}

#[pyfunction]
fn evm_h160_from_public_key(public_key: &[u8]) -> PyResult<[u8; 20]> {
    let public: [u8; 33] = public_key
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("compressed public key required"))?;
    keys::h160_from_ecdsa_public(&sp_core::ecdsa::Public::from(public)).map_err(to_py_err)
}

#[pyfunction]
fn evm_mapped_account(address: &[u8]) -> PyResult<[u8; 32]> {
    let address: &[u8; 20] = address
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("H160 must be 20 bytes"))?;
    Ok(keys::mapped_evm_account(address))
}

#[pyfunction]
fn evm_bind_message(genesis_hash: &[u8], address: &[u8], pq_public: &[u8]) -> PyResult<String> {
    let address: &[u8; 20] = address
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("H160 must be 20 bytes"))?;
    Ok(keys::h160_bind_message(
        &genesis(genesis_hash)?,
        address,
        pq_public,
    ))
}

#[pyfunction]
fn evm_path(index: u32) -> String {
    keys::eth_path(index)
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(evm_bind_from_mnemonic, module)?)?;
    module.add_function(wrap_pyfunction!(evm_bind_from_private_key, module)?)?;
    module.add_function(wrap_pyfunction!(evm_pq_key_from_mnemonic, module)?)?;
    module.add_function(wrap_pyfunction!(evm_private_key_from_mnemonic, module)?)?;
    module.add_function(wrap_pyfunction!(evm_commitment_bind_message, module)?)?;
    module.add_function(wrap_pyfunction!(
        evm_commitment_signature_from_private_key,
        module
    )?)?;
    module.add_function(wrap_pyfunction!(evm_h160_from_private_key, module)?)?;
    module.add_function(wrap_pyfunction!(evm_h160_from_public_key, module)?)?;
    module.add_function(wrap_pyfunction!(evm_mapped_account, module)?)?;
    module.add_function(wrap_pyfunction!(evm_bind_message, module)?)?;
    module.add_function(wrap_pyfunction!(evm_path, module)?)?;
    module.add("EVM_DEFAULT_PATH", keys::DEFAULT_ETH_PATH)?;
    Ok(())
}
