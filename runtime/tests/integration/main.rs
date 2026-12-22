// Consolidated runtime integration tests.
//
// Keeping these modules in one integration test crate avoids linking 38
// separate test binaries against node-subtensor-runtime while preserving
// full test isolation under nextest. `fee_baseline.rs` stays top-level so
// its insta snapshot paths remain unchanged.

mod account_conversion;
mod alpha_only_coldkey_fees;
mod balances_dust;
mod block_step_budget;
mod claim_root_weight;
mod coldkey_swap;
mod coldkey_swap_fees;
mod coldkey_swap_pq_envelopes;
mod crowdloan_registration;
mod evm_alias_registration;
mod evm_contract_value_transfer;
mod evm_security;
mod evm_transaction_fee;
mod gamma_emission_whitelist_weight;
mod ghsa_repro;
mod hashed_evm;
mod lending;
mod lending_coldkey_weight;
mod limit_orders;
mod metadata;
mod mldsa_reference_fees;
mod native_fee_rates;
mod pq_aura_shield;
mod pq_evm_enforcement;
mod pq_evm_freeze_scope;
mod pq_governance_recovery;
mod pq_hashed_freeze;
mod pq_key_migration;
mod pq_proxy_precompile;
mod pq_rolling_commitment;
mod pq_sdk_encoding;
mod pq_seed_proof;
mod pq_sudo_parity;
mod precompiles;
mod rails;
mod session_keys;
mod stake_exit_gas;
mod sudo_wrapper;
mod transaction_priority;
