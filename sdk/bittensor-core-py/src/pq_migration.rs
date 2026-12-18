//! Thin bindings for bound-address PQ migration wallets.

use std::path::Path;

use bittensor_core::keys::mini_secret_from_mnemonic as core_mini_secret_from_mnemonic;
use bittensor_core::{
    keyfiles::{decrypt_keyfile_data, encrypt_keyfile_data, read_keyfile_bytes},
    keys::{self, MlDsa44PqMigrationKeypair, PqMigrationKeypair, SlhPqMigrationKeypair},
    signers::{MlDsa44PqMigrationSigner, PqMigrationSigner, SlhPqMigrationSigner},
};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyModule};

use crate::errors::to_py_err;

fn address(bytes: &[u8]) -> PyResult<[u8; 32]> {
    bytes
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("address must be 32 bytes"))
}

fn commitment32(bytes: &[u8]) -> PyResult<[u8; 32]> {
    bytes
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("commitment must be 32 bytes"))
}

fn save_encrypted_keyfile(path: &Path, encrypted: &[u8], overwrite: bool) -> PyResult<()> {
    bittensor_core::keyfiles::write_keyfile_atomic(path, encrypted, overwrite).map_err(|error| {
        let message = error.to_string();
        if !overwrite
            && (message.contains("refusing to overwrite existing keyfile")
                || path.symlink_metadata().is_ok())
        {
            pyo3::exceptions::PyFileExistsError::new_err(message)
        } else {
            pyo3::exceptions::PyIOError::new_err(message)
        }
    })
}

#[pyclass(name = "P384RollingKeypair")]
pub struct P384RollingKeypairPy {
    inner: keys::P384RollingKeypair,
}

#[pymethods]
impl P384RollingKeypairPy {
    /// Derive a rolling keypair from an already-derived 32-byte PQ seed.
    #[staticmethod]
    fn from_pq_seed(pq_seed: &[u8], index: u32) -> PyResult<Self> {
        let pq_seed: &[u8; 32] = pq_seed
            .try_into()
            .map_err(|_| pyo3::exceptions::PyValueError::new_err("P-384 seed must be 32 bytes"))?;
        Ok(Self {
            inner: keys::P384RollingKeypair::from_pq_seed(pq_seed, index),
        })
    }

    /// Derive a rolling keypair from a classical 32-byte mini-secret by first deriving
    /// `derive_pq_seed(mini_secret)`, matching Rust `P384RollingKeypair::from_mini_secret`.
    #[staticmethod]
    fn from_mini_secret(mini_secret: &[u8], index: u32) -> PyResult<Self> {
        let mini_secret: &[u8; 32] = mini_secret.try_into().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err("mini secret must be exactly 32 bytes")
        })?;
        Ok(Self {
            inner: keys::P384RollingKeypair::from_mini_secret(mini_secret, index),
        })
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.public_key())
    }

    #[getter]
    fn commitment<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.commitment())
    }

    #[getter]
    fn index(&self) -> u32 {
        self.inner.index()
    }

    #[staticmethod]
    fn recover(seed: &[u8], commitment: &[u8], scan_limit: u32) -> PyResult<Self> {
        let seed: &[u8; 32] = seed
            .try_into()
            .map_err(|_| pyo3::exceptions::PyValueError::new_err("P-384 seed must be 32 bytes"))?;
        let commitment = commitment32(commitment)?;
        let inner =
            keys::P384RollingKeypair::recover(seed, commitment, scan_limit).map_err(to_py_err)?;
        Ok(Self { inner })
    }

    #[staticmethod]
    fn recover_from(
        seed: &[u8],
        expected_commitment: &[u8],
        start_index: u32,
        max_steps: u32,
    ) -> PyResult<Option<Self>> {
        let seed: &[u8; 32] = seed
            .try_into()
            .map_err(|_| pyo3::exceptions::PyValueError::new_err("P-384 seed must be 32 bytes"))?;
        let commitment = commitment32(expected_commitment)?;
        Ok(
            keys::P384RollingKeypair::recover_from(seed, commitment, start_index, max_steps)
                .map(|inner| Self { inner }),
        )
    }

    /// Return `{pubkey, sig, next}`; the transport supplies signature variant 4.
    fn sign<'py>(&self, py: Python<'py>, payload: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
        let signature = self.inner.sign_next_owned(payload).map_err(to_py_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 32);
        encoded.extend_from_slice(&signature.pubkey);
        encoded.extend_from_slice(&signature.sig);
        encoded.extend_from_slice(&signature.next);
        Ok(PyBytes::new(py, &encoded))
    }

    /// Return `{pubkey, sig, next_alg, next_hash}`; the transport supplies signature variant 7.
    fn sign_transition<'py>(
        &self,
        py: Python<'py>,
        payload: &[u8],
        next_alg: u8,
        next_hash: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let next_hash = commitment32(next_hash)?;
        let signature = self
            .inner
            .sign_transition(payload, next_alg, next_hash)
            .map_err(to_py_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 1 + 32);
        encoded.extend_from_slice(&signature.pubkey);
        encoded.extend_from_slice(&signature.sig);
        encoded.push(signature.next_alg);
        encoded.extend_from_slice(&signature.next_hash);
        Ok(PyBytes::new(py, &encoded))
    }

    fn next_keypair(&self) -> PyResult<Self> {
        Ok(Self {
            inner: self.inner.next_keypair().map_err(to_py_err)?,
        })
    }
}

#[pyclass(name = "PqMigrationKeypair")]
pub struct PqMigrationKeypairPy {
    pub(crate) inner: PqMigrationKeypair,
}

#[pymethods]
impl PqMigrationKeypairPy {
    #[staticmethod]
    fn generate() -> PyResult<Self> {
        Ok(Self {
            inner: PqMigrationKeypair::generate().map_err(to_py_err)?,
        })
    }

    #[staticmethod]
    fn from_mini_secret(mini_secret: &[u8]) -> PyResult<Self> {
        let mini_secret: &[u8; 32] = mini_secret.try_into().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err("mini secret must be exactly 32 bytes")
        })?;
        Ok(Self {
            inner: PqMigrationKeypair::from_mini_secret(mini_secret).map_err(to_py_err)?,
        })
    }

    #[staticmethod]
    #[pyo3(signature = (mnemonic, password=None))]
    fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> PyResult<Self> {
        Ok(Self {
            inner: PqMigrationKeypair::from_mnemonic(mnemonic, password).map_err(to_py_err)?,
        })
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.inner.public_key())
    }

    fn p384_rolling_keypair(&self, index: u32) -> P384RollingKeypairPy {
        P384RollingKeypairPy {
            inner: self.inner.p384_rolling_keypair(index),
        }
    }

    #[pyo3(signature = (expected_commitment, start_index=0, max_steps=100_000))]
    fn recover_p384_rolling(
        &self,
        expected_commitment: &[u8],
        start_index: u32,
        max_steps: u32,
    ) -> PyResult<Option<P384RollingKeypairPy>> {
        let commitment = commitment32(expected_commitment)?;
        Ok(self
            .inner
            .recover_p384_rolling(commitment, start_index, max_steps)
            .map(|inner| P384RollingKeypairPy { inner }))
    }

    fn sign_ec_binding<'py>(
        &self,
        py: Python<'py>,
        genesis_hash: &[u8],
        account: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let genesis_hash = address(genesis_hash)?;
        let account = address(account)?;
        let signature = self
            .inner
            .sign_ec_binding(genesis_hash, account)
            .map_err(to_py_err)?;
        if !keys::verify_ec_binding(self.inner.public_key(), genesis_hash, account, &signature) {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "local PQ binding signature verification failed",
            ));
        }
        Ok(PyBytes::new(py, &signature))
    }

    fn signer(&self, bound_address: &[u8]) -> PyResult<PqMigrationSignerPy> {
        Ok(PqMigrationSignerPy {
            inner: PqMigrationSigner::new(self.inner.clone(), address(bound_address)?),
        })
    }

    #[pyo3(signature = (path, password, bound_address, overwrite=false))]
    fn save(
        &self,
        path: &str,
        password: &str,
        bound_address: &[u8],
        overwrite: bool,
    ) -> PyResult<()> {
        let plain =
            keys::pq_keyfile_data(&self.inner, address(bound_address)?, 42).map_err(to_py_err)?;
        let encrypted = encrypt_keyfile_data(&plain, password).map_err(to_py_err)?;
        save_encrypted_keyfile(Path::new(path), &encrypted, overwrite)
    }

    #[staticmethod]
    #[pyo3(signature = (path, password, bound_address=None))]
    fn load<'py>(
        py: Python<'py>,
        path: &str,
        password: &str,
        bound_address: Option<&[u8]>,
    ) -> PyResult<(Self, Bound<'py, PyBytes>)> {
        let encrypted = read_keyfile_bytes(Path::new(path))
            .map_err(|error| pyo3::exceptions::PyIOError::new_err(error.to_string()))?;
        let plain = decrypt_keyfile_data(&encrypted, Some(password)).map_err(to_py_err)?;
        let expected = bound_address.map(address).transpose()?;
        let (inner, address) =
            keys::pq_keypair_from_keyfile_data(&plain, expected).map_err(to_py_err)?;
        Ok((Self { inner }, PyBytes::new(py, &address)))
    }

    #[getter]
    fn pq_seed_bytes<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        let seed = self.inner.pq_seed_bytes();
        PyBytes::new(py, seed.as_slice())
    }

    #[staticmethod]
    fn from_pq_seed(seed: &[u8]) -> PyResult<Self> {
        let seed: &[u8; 32] = seed
            .try_into()
            .map_err(|_| pyo3::exceptions::PyValueError::new_err("PQ seed must be 32 bytes"))?;
        Ok(Self {
            inner: PqMigrationKeypair::from_pq_seed_ref(seed).map_err(to_py_err)?,
        })
    }
}

#[pyclass(name = "PqMigrationSigner")]
pub struct PqMigrationSignerPy {
    inner: PqMigrationSigner,
}

#[pymethods]
impl PqMigrationSignerPy {
    #[staticmethod]
    fn from_keyfile(path: &str, password: &str, bound_address: &[u8]) -> PyResult<Self> {
        let encrypted = read_keyfile_bytes(Path::new(path))
            .map_err(|error| pyo3::exceptions::PyIOError::new_err(error.to_string()))?;
        let plain = decrypt_keyfile_data(&encrypted, Some(password)).map_err(to_py_err)?;
        let bound_address = address(bound_address)?;
        let (key, _) =
            keys::pq_keypair_from_keyfile_data(&plain, Some(bound_address)).map_err(to_py_err)?;
        Ok(Self {
            inner: PqMigrationSigner::new(key, bound_address),
        })
    }

    #[getter]
    fn address<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.address())
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.inner.public_key())
    }

    #[getter]
    fn bound_address<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.address())
    }

    /// Recovery material for deterministic rolling derivation from any supported migration path.
    #[getter]
    fn pq_seed<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        let seed = self.inner.key().pq_seed_bytes();
        PyBytes::new(py, seed.as_slice())
    }

    #[getter]
    fn signature_version(&self) -> u8 {
        keys::PQ_MIGRATION_SIGNATURE_VERSION
    }

    fn p384_rolling_keypair(&self, index: u32) -> P384RollingKeypairPy {
        P384RollingKeypairPy {
            inner: self.inner.p384_rolling_keypair(index),
        }
    }

    #[pyo3(signature = (expected_commitment, start_index=0, max_steps=100_000))]
    fn recover_p384_rolling(
        &self,
        expected_commitment: &[u8],
        start_index: u32,
        max_steps: u32,
    ) -> PyResult<Option<P384RollingKeypairPy>> {
        let commitment = commitment32(expected_commitment)?;
        Ok(self
            .inner
            .recover_p384_rolling(commitment, start_index, max_steps)
            .map(|inner| P384RollingKeypairPy { inner }))
    }

    /// Sign a rolling P-384 transaction payload at `index` inside Rust without
    /// exposing raw seed bytes to Python.
    fn sign_p384_rolling<'py>(
        &self,
        py: Python<'py>,
        index: u32,
        payload: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let signature = self
            .inner
            .sign_p384_rolling(index, payload)
            .map_err(to_py_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 32);
        encoded.extend_from_slice(&signature.pubkey);
        encoded.extend_from_slice(&signature.sig);
        encoded.extend_from_slice(&signature.next);
        Ok(PyBytes::new(py, &encoded))
    }

    /// Sign a rolling P-384 -> ML-DSA (or rolling) commitment transition at `index`
    /// inside Rust without exposing raw seed bytes to Python (signature variant 7).
    fn sign_p384_transition<'py>(
        &self,
        py: Python<'py>,
        index: u32,
        payload: &[u8],
        next_alg: u8,
        next_hash: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let next_hash = commitment32(next_hash)?;
        let signature = self
            .inner
            .sign_p384_transition(index, payload, next_alg, next_hash)
            .map_err(to_py_err)?;
        let mut encoded = Vec::with_capacity(49 + 96 + 1 + 32);
        encoded.extend_from_slice(&signature.pubkey);
        encoded.extend_from_slice(&signature.sig);
        encoded.push(signature.next_alg);
        encoded.extend_from_slice(&signature.next_hash);
        Ok(PyBytes::new(py, &encoded))
    }

    /// Return SCALE `PqMlDsa65Reveal { signer, pubkey, sig }` fields, without the enum variant.
    fn sign_reveal<'py>(&self, py: Python<'py>, payload: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(
            py,
            &self.inner.sign_reveal(payload).map_err(to_py_err)?,
        ))
    }

    /// Return SCALE `PqMlDsa65 { signer, sig }` fields, without the enum variant.
    fn sign<'py>(&self, py: Python<'py>, payload: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
        use codec::Encode;
        let signature = self.inner.sign(payload).map_err(to_py_err)?;
        Ok(PyBytes::new(py, &signature.encode()))
    }

    /// Sign the ML-DSA-65 proof-of-possession payload for `PqKeys::bind_h160_with_ec_signature`.
    fn sign_h160_binding<'py>(
        &self,
        py: Python<'py>,
        genesis_hash: &[u8],
        h160: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let genesis = address(genesis_hash)?;
        let h160: [u8; 20] = h160.try_into().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err("H160 address must be 20 bytes")
        })?;
        let payload = keys::h160_bind_pq_payload(&genesis, &h160);
        let signature = self
            .inner
            .key()
            .sign_for_address_with_randomness(keys::mapped_evm_account(&h160), &payload, &[0; 32])
            .map_err(to_py_err)?;
        Ok(PyBytes::new(py, &signature.sig))
    }
}

#[pyfunction]
fn verify_pq_transaction(public_key: &[u8], payload: &[u8], signature: &[u8]) -> bool {
    let Ok(public_key): Result<&[u8; keys::PQ_PUBLIC_KEY_LEN], _> = public_key.try_into() else {
        return false;
    };
    let Ok(signature): Result<&[u8; keys::PQ_SIGNATURE_LEN], _> = signature.try_into() else {
        return false;
    };
    keys::verify_pq_transaction(public_key, payload, signature)
}

#[pyfunction]
#[pyo3(signature = (phrase, passphrase=""))]
fn bip39_seed_from_mnemonic<'py>(
    py: Python<'py>,
    phrase: &str,
    passphrase: &str,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed = keys::bip39_seed_from_mnemonic(phrase, passphrase).map_err(to_py_err)?;
    Ok(PyBytes::new(py, seed.as_ref()))
}

#[pyfunction]
fn parse_bip32_path(path: &str) -> PyResult<Vec<u32>> {
    keys::parse_bip32_path(path).map_err(to_py_err)
}

#[pyfunction]
#[pyo3(signature = (account=0, index=0))]
fn ledger_path(account: u32, index: u32) -> PyResult<Vec<u32>> {
    keys::ledger_path(account, index)
        .map(|path| path.to_vec())
        .map_err(to_py_err)
}

#[pyfunction]
#[pyo3(signature = (index=0))]
fn default_evm_path(index: u32) -> PyResult<Vec<u32>> {
    keys::default_evm_path(index)
        .map(|path| path.to_vec())
        .map_err(to_py_err)
}

#[pyfunction]
fn derive_ledger_address<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let addr = keys::derive_ledger_address(seed, &path).map_err(to_py_err)?;
    Ok(PyBytes::new(py, &addr))
}

#[pyfunction]
fn derive_evm_address<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let addr = keys::derive_evm_address(seed, &path).map_err(to_py_err)?;
    Ok(PyBytes::new(py, &addr))
}

#[pyfunction]
fn derive_ledger_pq_seed<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let pq_seed = keys::derive_ledger_pq_seed(seed, &path).map_err(to_py_err)?;
    Ok(PyBytes::new(py, pq_seed.as_ref()))
}

#[pyfunction]
fn derive_evm_pq_seed<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let pq_seed = keys::derive_evm_pq_seed(seed, &path).map_err(to_py_err)?;
    Ok(PyBytes::new(py, pq_seed.as_ref()))
}

#[pyfunction]
fn derive_ledger_hashed_v1_seed<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let rotating_seed = keys::derive_ledger_hashed_v1_seed(seed, &path).map_err(to_py_err)?;
    Ok(PyBytes::new(py, rotating_seed.as_ref()))
}

#[pyfunction]
fn derive_evm_hashed_v1_seed<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let rotating_seed = keys::derive_evm_hashed_v1_seed(seed, &path).map_err(to_py_err)?;
    Ok(PyBytes::new(py, rotating_seed.as_ref()))
}

#[pyfunction]
fn verify_ml_dsa_44_pq_transaction(public_key: &[u8], payload: &[u8], signature: &[u8]) -> bool {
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

#[cfg(feature = "pq-prover")]
#[pyfunction]
fn prove_ledger_migration<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
    address: &[u8],
    pq_public: &[u8],
    key_alg: u8,
    genesis_hash: &[u8],
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let address = self::address(address)?;
    let genesis_hash = self::address(genesis_hash)?;
    let receipt = py.allow_threads(|| {
        bittensor_core::pq_prover::prove_ledger_migration(
            seed,
            &path,
            address,
            key_alg,
            pq_public,
            genesis_hash,
        )
    });
    Ok(PyBytes::new(py, &receipt.map_err(to_py_err)?))
}

#[cfg(feature = "pq-prover")]
#[pyfunction]
fn prove_evm_migration<'py>(
    py: Python<'py>,
    seed: &[u8],
    path: Vec<u32>,
    address: &[u8],
    pq_public: &[u8],
    key_alg: u8,
    genesis_hash: &[u8],
) -> PyResult<Bound<'py, PyBytes>> {
    let seed: &[u8; 64] = seed
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("BIP39 seed must be 64 bytes"))?;
    let address: [u8; 20] = address
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("H160 address must be 20 bytes"))?;
    let genesis_hash = self::address(genesis_hash)?;
    let receipt = py.allow_threads(|| {
        bittensor_core::pq_prover::prove_evm_migration(
            seed,
            &path,
            address,
            key_alg,
            pq_public,
            genesis_hash,
        )
    });
    Ok(PyBytes::new(py, &receipt.map_err(to_py_err)?))
}

#[pyclass(name = "SlhPqMigrationKeypair")]
pub struct SlhPqMigrationKeypairPy {
    inner: SlhPqMigrationKeypair,
}

#[pymethods]
impl SlhPqMigrationKeypairPy {
    #[staticmethod]
    fn generate() -> PyResult<Self> {
        Ok(Self {
            inner: SlhPqMigrationKeypair::generate().map_err(to_py_err)?,
        })
    }

    #[staticmethod]
    fn from_mini_secret(mini_secret: &[u8]) -> PyResult<Self> {
        let mini_secret: &[u8; 32] = mini_secret.try_into().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err("mini secret must be exactly 32 bytes")
        })?;
        Ok(Self {
            inner: SlhPqMigrationKeypair::from_mini_secret(mini_secret),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (mnemonic, password=None))]
    fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> PyResult<Self> {
        Ok(Self {
            inner: SlhPqMigrationKeypair::from_mnemonic(mnemonic, password).map_err(to_py_err)?,
        })
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.inner.public_key())
    }

    fn sign_ec_binding<'py>(
        &self,
        py: Python<'py>,
        genesis_hash: &[u8],
        account: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let genesis_hash = address(genesis_hash)?;
        let account = address(account)?;
        let signature = self
            .inner
            .sign_ec_binding(genesis_hash, account)
            .map_err(to_py_err)?;
        if !keys::verify_slh_ec_binding(self.inner.public_key(), genesis_hash, account, &signature)
        {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "local PQ binding signature verification failed",
            ));
        }
        Ok(PyBytes::new(py, &signature))
    }

    fn signer(&self, bound_address: &[u8]) -> PyResult<SlhPqMigrationSignerPy> {
        Ok(SlhPqMigrationSignerPy {
            inner: SlhPqMigrationSigner::new(self.inner.clone(), address(bound_address)?),
        })
    }

    #[pyo3(signature = (path, password, bound_address, overwrite=false))]
    fn save(
        &self,
        path: &str,
        password: &str,
        bound_address: &[u8],
        overwrite: bool,
    ) -> PyResult<()> {
        let plain = keys::slh_pq_keyfile_data(&self.inner, address(bound_address)?, 42)
            .map_err(to_py_err)?;
        let encrypted = encrypt_keyfile_data(&plain, password).map_err(to_py_err)?;
        save_encrypted_keyfile(Path::new(path), &encrypted, overwrite)
    }

    #[staticmethod]
    #[pyo3(signature = (path, password, bound_address=None))]
    fn load<'py>(
        py: Python<'py>,
        path: &str,
        password: &str,
        bound_address: Option<&[u8]>,
    ) -> PyResult<(Self, Bound<'py, PyBytes>)> {
        let encrypted = read_keyfile_bytes(Path::new(path))
            .map_err(|error| pyo3::exceptions::PyIOError::new_err(error.to_string()))?;
        let plain = decrypt_keyfile_data(&encrypted, Some(password)).map_err(to_py_err)?;
        let (inner, address) =
            keys::slh_pq_keypair_from_keyfile_data(&plain, bound_address.map(address).transpose()?)
                .map_err(to_py_err)?;
        Ok((Self { inner }, PyBytes::new(py, &address)))
    }
}

#[pyclass(name = "SlhPqMigrationSigner")]
pub struct SlhPqMigrationSignerPy {
    inner: SlhPqMigrationSigner,
}

#[pymethods]
impl SlhPqMigrationSignerPy {
    #[staticmethod]
    fn from_keyfile(path: &str, password: &str, bound_address: &[u8]) -> PyResult<Self> {
        let encrypted = read_keyfile_bytes(Path::new(path))
            .map_err(|error| pyo3::exceptions::PyIOError::new_err(error.to_string()))?;
        let plain = decrypt_keyfile_data(&encrypted, Some(password)).map_err(to_py_err)?;
        let bound_address = address(bound_address)?;
        let (key, _) = keys::slh_pq_keypair_from_keyfile_data(&plain, Some(bound_address))
            .map_err(to_py_err)?;
        Ok(Self {
            inner: SlhPqMigrationSigner::new(key, bound_address),
        })
    }

    #[getter]
    fn address<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.address())
    }

    #[getter]
    fn bound_address<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.address())
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.inner.public_key())
    }

    #[getter]
    fn signature_version(&self) -> u8 {
        keys::PQ_SLH_MIGRATION_SIGNATURE_VERSION
    }

    fn sign<'py>(&self, py: Python<'py>, payload: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
        use codec::Encode;
        let signature = self.inner.sign(payload).map_err(to_py_err)?;
        Ok(PyBytes::new(py, &signature.encode()))
    }
}

#[pyclass(name = "MlDsa44PqMigrationKeypair")]
pub struct MlDsa44PqMigrationKeypairPy {
    inner: MlDsa44PqMigrationKeypair,
}

#[pymethods]
impl MlDsa44PqMigrationKeypairPy {
    #[staticmethod]
    fn generate() -> PyResult<Self> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::generate().map_err(to_py_err)?,
        })
    }

    #[staticmethod]
    fn from_mini_secret(mini_secret: &[u8]) -> PyResult<Self> {
        let mini_secret: &[u8; 32] = mini_secret.try_into().map_err(|_| {
            pyo3::exceptions::PyValueError::new_err("mini secret must be exactly 32 bytes")
        })?;
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::from_mini_secret(mini_secret),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (mnemonic, password=None))]
    fn from_mnemonic(mnemonic: &str, password: Option<&str>) -> PyResult<Self> {
        Ok(Self {
            inner: MlDsa44PqMigrationKeypair::from_mnemonic(mnemonic, password)
                .map_err(to_py_err)?,
        })
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.inner.public_key())
    }

    fn sign_ec_binding<'py>(
        &self,
        py: Python<'py>,
        genesis_hash: &[u8],
        account: &[u8],
    ) -> PyResult<Bound<'py, PyBytes>> {
        let genesis_hash = address(genesis_hash)?;
        let account = address(account)?;
        let signature = self
            .inner
            .sign_sudo_binding(genesis_hash, account)
            .map_err(to_py_err)?;
        if !keys::verify_ml_dsa_44_sudo_binding(
            self.inner.public_key(),
            genesis_hash,
            account,
            &signature,
        ) {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "local ML-DSA-44 binding signature verification failed",
            ));
        }
        Ok(PyBytes::new(py, &signature))
    }

    fn signer(&self, bound_address: &[u8]) -> PyResult<MlDsa44PqMigrationSignerPy> {
        Ok(MlDsa44PqMigrationSignerPy {
            inner: MlDsa44PqMigrationSigner::new(self.inner.clone(), address(bound_address)?),
        })
    }

    #[pyo3(signature = (path, password, bound_address, overwrite=false))]
    fn save(
        &self,
        path: &str,
        password: &str,
        bound_address: &[u8],
        overwrite: bool,
    ) -> PyResult<()> {
        let plain = keys::ml_dsa_44_pq_keyfile_data(&self.inner, address(bound_address)?, 42)
            .map_err(to_py_err)?;
        let encrypted = encrypt_keyfile_data(&plain, password).map_err(to_py_err)?;
        save_encrypted_keyfile(Path::new(path), &encrypted, overwrite)
    }

    #[staticmethod]
    #[pyo3(signature = (path, password, bound_address=None))]
    fn load<'py>(
        py: Python<'py>,
        path: &str,
        password: &str,
        bound_address: Option<&[u8]>,
    ) -> PyResult<(Self, Bound<'py, PyBytes>)> {
        let encrypted = read_keyfile_bytes(Path::new(path))
            .map_err(|error| pyo3::exceptions::PyIOError::new_err(error.to_string()))?;
        let plain = decrypt_keyfile_data(&encrypted, Some(password)).map_err(to_py_err)?;
        let (inner, address) = keys::ml_dsa_44_pq_keypair_from_keyfile_data(
            &plain,
            bound_address.map(address).transpose()?,
        )
        .map_err(to_py_err)?;
        Ok((Self { inner }, PyBytes::new(py, &address)))
    }
}

#[pyclass(name = "MlDsa44PqMigrationSigner")]
pub struct MlDsa44PqMigrationSignerPy {
    inner: MlDsa44PqMigrationSigner,
}

#[pymethods]
impl MlDsa44PqMigrationSignerPy {
    #[staticmethod]
    fn from_keyfile(path: &str, password: &str, bound_address: &[u8]) -> PyResult<Self> {
        let encrypted = read_keyfile_bytes(Path::new(path))
            .map_err(|error| pyo3::exceptions::PyIOError::new_err(error.to_string()))?;
        let plain = decrypt_keyfile_data(&encrypted, Some(password)).map_err(to_py_err)?;
        let bound_address = address(bound_address)?;
        let (key, _) = keys::ml_dsa_44_pq_keypair_from_keyfile_data(&plain, Some(bound_address))
            .map_err(to_py_err)?;
        Ok(Self {
            inner: MlDsa44PqMigrationSigner::new(key, bound_address),
        })
    }

    #[getter]
    fn address<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.address())
    }

    #[getter]
    fn bound_address<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.inner.address())
    }

    #[getter]
    fn public_key<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.inner.public_key())
    }

    #[getter]
    fn signature_version(&self) -> u8 {
        keys::PQ_ML_DSA_44_SIGNATURE_VERSION
    }

    fn sign<'py>(&self, py: Python<'py>, payload: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
        use codec::Encode;
        let signature = self.inner.sign(payload).map_err(to_py_err)?;
        Ok(PyBytes::new(py, &signature.encode()))
    }
}

#[cfg(feature = "pq-prover")]
#[pyfunction]
#[pyo3(signature = (mini_secret, pq_public, key_alg, genesis_hash, classical_scheme=0))]
fn migrate_proof<'py>(
    py: Python<'py>,
    mini_secret: &[u8],
    pq_public: &[u8],
    key_alg: u8,
    genesis_hash: &[u8],
    classical_scheme: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    let mini_secret: &[u8; 32] = mini_secret.try_into().map_err(|_| {
        pyo3::exceptions::PyValueError::new_err("mini secret must be exactly 32 bytes")
    })?;
    let genesis_hash = self::address(genesis_hash)?;
    let receipt = py.allow_threads(|| {
        bittensor_core::pq_prover::prove_mini_secret_with_scheme(
            mini_secret,
            key_alg,
            pq_public,
            genesis_hash,
            classical_scheme,
        )
    });
    Ok(PyBytes::new(py, &receipt.map_err(to_py_err)?))
}

#[pyfunction]
#[pyo3(signature = (mnemonic, password=None))]
fn mini_secret_from_mnemonic<'py>(
    py: Python<'py>,
    mnemonic: &str,
    password: Option<&str>,
) -> PyResult<Bound<'py, PyBytes>> {
    let secret = core_mini_secret_from_mnemonic(mnemonic, password).map_err(to_py_err)?;
    Ok(PyBytes::new(py, secret.as_slice()))
}

#[pyfunction]
#[pyo3(signature = (mnemonic, password=None, suri_path="", classical_scheme=0))]
fn derive_substrate_suri_address<'py>(
    py: Python<'py>,
    mnemonic: &str,
    password: Option<&str>,
    suri_path: &str,
    classical_scheme: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    let addr = keys::derive_substrate_suri_address(mnemonic, password, suri_path, classical_scheme)
        .map_err(to_py_err)?;
    Ok(PyBytes::new(py, &addr))
}

#[pyfunction]
#[pyo3(signature = (mnemonic, password=None, suri_path="", classical_scheme=0))]
fn derive_substrate_suri_pq_seed<'py>(
    py: Python<'py>,
    mnemonic: &str,
    password: Option<&str>,
    suri_path: &str,
    classical_scheme: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    let seed = keys::derive_substrate_suri_pq_seed(mnemonic, password, suri_path, classical_scheme)
        .map_err(to_py_err)?;
    Ok(PyBytes::new(py, seed.as_slice()))
}

#[cfg(feature = "pq-prover")]
#[pyfunction]
#[pyo3(signature = (mnemonic, pq_public, key_alg, genesis_hash, password="", suri_path="", address=None, classical_scheme=0))]
#[allow(clippy::too_many_arguments)]
fn prove_mnemonic_migration<'py>(
    py: Python<'py>,
    mnemonic: &str,
    pq_public: &[u8],
    key_alg: u8,
    genesis_hash: &[u8],
    password: &str,
    suri_path: &str,
    address: Option<&[u8]>,
    classical_scheme: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    let expected = address.map(self::address).transpose()?;
    let genesis_hash = self::address(genesis_hash)?;
    let receipt = py.allow_threads(|| {
        bittensor_core::pq_prover::prove_substrate_mnemonic_migration(
            mnemonic,
            password,
            suri_path,
            expected,
            key_alg,
            pq_public,
            genesis_hash,
            classical_scheme,
        )
    });
    Ok(PyBytes::new(py, &receipt.map_err(to_py_err)?))
}

#[cfg(feature = "pq-prover")]
#[pyfunction]
#[pyo3(signature = (mnemonic, path, address, pq_public, key_alg, genesis_hash, passphrase=""))]
#[allow(clippy::too_many_arguments)]
fn prove_ledger_mnemonic_migration<'py>(
    py: Python<'py>,
    mnemonic: &str,
    path: Vec<u32>,
    address: &[u8],
    pq_public: &[u8],
    key_alg: u8,
    genesis_hash: &[u8],
    passphrase: &str,
) -> PyResult<Bound<'py, PyBytes>> {
    let address = self::address(address)?;
    let genesis_hash = self::address(genesis_hash)?;
    let receipt = py.allow_threads(|| {
        bittensor_core::pq_prover::prove_ledger_mnemonic_migration(
            mnemonic,
            passphrase,
            &path,
            address,
            key_alg,
            pq_public,
            genesis_hash,
        )
    });
    Ok(PyBytes::new(py, &receipt.map_err(to_py_err)?))
}

#[cfg(feature = "pq-prover")]
#[pyfunction]
#[pyo3(signature = (mnemonic, path, address, pq_public, key_alg, genesis_hash, passphrase=""))]
#[allow(clippy::too_many_arguments)]
fn prove_evm_mnemonic_migration<'py>(
    py: Python<'py>,
    mnemonic: &str,
    path: Vec<u32>,
    address: &[u8],
    pq_public: &[u8],
    key_alg: u8,
    genesis_hash: &[u8],
    passphrase: &str,
) -> PyResult<Bound<'py, PyBytes>> {
    let address: [u8; 20] = address
        .try_into()
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("H160 address must be 20 bytes"))?;
    let genesis_hash = self::address(genesis_hash)?;
    let receipt = py.allow_threads(|| {
        bittensor_core::pq_prover::prove_evm_mnemonic_migration(
            mnemonic,
            passphrase,
            &path,
            address,
            key_alg,
            pq_public,
            genesis_hash,
        )
    });
    Ok(PyBytes::new(py, &receipt.map_err(to_py_err)?))
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PqMigrationKeypairPy>()?;
    module.add_class::<P384RollingKeypairPy>()?;
    module.add_class::<PqMigrationSignerPy>()?;
    module.add_class::<SlhPqMigrationKeypairPy>()?;
    module.add_class::<SlhPqMigrationSignerPy>()?;
    module.add_class::<MlDsa44PqMigrationKeypairPy>()?;
    module.add_class::<MlDsa44PqMigrationSignerPy>()?;
    module.add_function(wrap_pyfunction!(mini_secret_from_mnemonic, module)?)?;
    module.add_function(wrap_pyfunction!(derive_substrate_suri_address, module)?)?;
    module.add_function(wrap_pyfunction!(derive_substrate_suri_pq_seed, module)?)?;
    module.add_function(wrap_pyfunction!(verify_pq_transaction, module)?)?;
    module.add_function(wrap_pyfunction!(verify_ml_dsa_44_pq_transaction, module)?)?;
    module.add(
        "PQ_MIGRATION_SIGNATURE_VERSION",
        keys::PQ_MIGRATION_SIGNATURE_VERSION,
    )?;
    module.add(
        "PQ_SLH_MIGRATION_SIGNATURE_VERSION",
        keys::PQ_SLH_MIGRATION_SIGNATURE_VERSION,
    )?;
    module.add(
        "PQ_ML_DSA_44_SIGNATURE_VERSION",
        keys::PQ_ML_DSA_44_SIGNATURE_VERSION,
    )?;
    #[cfg(feature = "pq-prover")]
    module.add_function(wrap_pyfunction!(migrate_proof, module)?)?;
    #[cfg(feature = "pq-prover")]
    module.add_function(wrap_pyfunction!(prove_mnemonic_migration, module)?)?;
    module.add_function(wrap_pyfunction!(bip39_seed_from_mnemonic, module)?)?;
    module.add_function(wrap_pyfunction!(parse_bip32_path, module)?)?;
    module.add_function(wrap_pyfunction!(ledger_path, module)?)?;
    module.add_function(wrap_pyfunction!(default_evm_path, module)?)?;
    module.add_function(wrap_pyfunction!(derive_ledger_address, module)?)?;
    module.add_function(wrap_pyfunction!(derive_evm_address, module)?)?;
    module.add_function(wrap_pyfunction!(derive_ledger_pq_seed, module)?)?;
    module.add_function(wrap_pyfunction!(derive_evm_pq_seed, module)?)?;
    module.add_function(wrap_pyfunction!(derive_ledger_hashed_v1_seed, module)?)?;
    module.add_function(wrap_pyfunction!(derive_evm_hashed_v1_seed, module)?)?;
    #[cfg(feature = "pq-prover")]
    module.add_function(wrap_pyfunction!(prove_ledger_migration, module)?)?;
    #[cfg(feature = "pq-prover")]
    module.add_function(wrap_pyfunction!(prove_evm_migration, module)?)?;
    #[cfg(feature = "pq-prover")]
    module.add_function(wrap_pyfunction!(prove_ledger_mnemonic_migration, module)?)?;
    #[cfg(feature = "pq-prover")]
    module.add_function(wrap_pyfunction!(prove_evm_mnemonic_migration, module)?)?;
    Ok(())
}
