//! PyO3 bindings for `bittensor-core`. No logic lives here: constructors,
//! method forwarding, error mapping, and Python-object materialization only.
//!
//! The module exposes the union of the retired `py_sp_core` and
//! `bittensor_drand` surfaces under one name, `bittensor_core`.

use pyo3::prelude::*;

mod digest;
mod errors;
mod keys;
#[cfg(feature = "ledger")]
mod ledger;
mod pow;
mod pq_evm;
mod pq_migration;
mod runtime;
mod timelock;
mod values;

#[pyfunction]
fn policy_evaluate(operation: &str, input: &str) -> String {
    ::bittensor_core::policy::evaluate_json(operation, input)
}

#[pyfunction]
#[pyo3(signature = (operation, input, signer=None))]
fn messaging_call(operation: &str, input: &str, signer: Option<&keys::Keypair>) -> String {
    ::bittensor_core::messaging::dispatch_json(operation, input, signer.map(|kp| &kp.inner))
}

/// The `bittensor_core` extension module (PyPI package `bittensor-core`).
#[pymodule]
fn bittensor_core(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(policy_evaluate, module)?)?;
    module.add_function(wrap_pyfunction!(messaging_call, module)?)?;
    module.add("__core_version__", env!("CARGO_PKG_VERSION"))?;
    module.add("KeyfileError", py.get_type::<errors::KeyfileError>())?;
    module.add(
        "WrongPasswordError",
        py.get_type::<errors::WrongPasswordError>(),
    )?;
    module.add("LedgerError", py.get_type::<errors::LedgerError>())?;
    digest::register(module)?;
    keys::register(module)?;
    pow::register(module)?;
    pq_migration::register(module)?;
    pq_evm::register(module)?;
    runtime::register(module)?;
    #[cfg(feature = "ledger")]
    ledger::register(module)?;
    timelock::register(module)?;
    Ok(())
}
