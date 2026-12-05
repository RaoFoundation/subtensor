//! Thin forwarding bindings; all EVM/PQ cryptographic work lives in Rust core.

use bittensor_core::keys::{self, EvmPqDerivation};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyModule};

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
    let parsed = bip39::Mnemonic::parse_normalized(mnemonic)
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("invalid mnemonic"))?;
    let seed = zeroize::Zeroizing::new(parsed.to_seed(passphrase.unwrap_or("")));
    let path = keys::path_numbers(path.unwrap_or(keys::DEFAULT_ETH_PATH)).map_err(to_py_err)?;
    let pq_seed = keys::derive_evm_pq_seed(&seed, &path);
    super::pq_migration::PqMigrationKeypairPy::from_pq_seed(pq_seed)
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
    Ok(keys::h160_from_ecdsa_public(&sp_core::ecdsa::Public::from(
        public,
    )))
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
    module.add_function(wrap_pyfunction!(evm_h160_from_private_key, module)?)?;
    module.add_function(wrap_pyfunction!(evm_h160_from_public_key, module)?)?;
    module.add_function(wrap_pyfunction!(evm_mapped_account, module)?)?;
    module.add_function(wrap_pyfunction!(evm_bind_message, module)?)?;
    module.add_function(wrap_pyfunction!(evm_path, module)?)?;
    module.add("EVM_DEFAULT_PATH", keys::DEFAULT_ETH_PATH)?;
    Ok(())
}
