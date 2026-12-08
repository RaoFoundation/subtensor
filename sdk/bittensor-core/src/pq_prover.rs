//! Host-only local proving for the pinned RISC Zero migration statement.
//! No prover network, RPC transport, or submission client is used here.

use pq_seed_statement::{
    key_commitment_hash, EvmPublicInputs, PublicInputs, CLASSICAL_EVM_SECP256K1_BIP32,
    CLASSICAL_LEDGER_ED25519_BIP32, CLASSICAL_SR25519, KEY_ALG_ML_DSA_65, KEY_ALG_P384_ROLLING,
    KEY_ALG_SLH_DSA_SHAKE128S,
};
use risc0_zkvm::{
    get_prover_server, ExecutorEnv, ExecutorImpl, InnerReceipt, ProverOpts, Receipt,
    SimpleSegmentRef, VerifierContext,
};
use sp_core::Pair;

use crate::error::CoreError;
use crate::keys::{KEY_ALG_HASHED_V1_ED25519, KEY_ALG_HASHED_V1_SR25519};
pub use crate::pq_guest::{
    RISC0_MIGRATION_IMAGE_ID, RISC0_MIGRATION_IMAGE_ID_HEX, RISC0_MNEMONIC_MIGRATION_IMAGE_ID,
    RISC0_MNEMONIC_MIGRATION_IMAGE_ID_HEX,
};

/// Ordinary Substrate Ed25519 (RFC 8032 from 32-byte mini-secret) classical scheme ID.
pub const CLASSICAL_ED25519: u8 = 1;
const SECRET_KIND_MNEMONIC: u8 = 0;
const SECRET_KIND_RAW: u8 = 1;

fn validate_pq_alg_and_public(alg: u8, pq_public: &[u8]) -> Result<(), CoreError> {
    let expected_len = match alg {
        KEY_ALG_P384_ROLLING => 49,
        KEY_ALG_ML_DSA_65 => 1952,
        KEY_ALG_SLH_DSA_SHAKE128S => 32,
        KEY_ALG_HASHED_V1_SR25519 | KEY_ALG_HASHED_V1_ED25519 => {
            if pq_public.len() != 32 || pq_public.iter().all(|&byte| byte == 0) {
                return Err(prover_err(
                    "invalid V1 rotating initial commitment: expected 32 non-zero bytes",
                ));
            }
            return Ok(());
        }
        _ => {
            return Err(prover_err(
                "unsupported key algorithm or invalid public key length",
            ));
        }
    };
    if pq_public.len() != expected_len {
        return Err(prover_err(
            "unsupported key algorithm or invalid public key length",
        ));
    }
    Ok(())
}

/// Wrap the checked-in, Docker-reproducible in-guest mnemonic/SURI/SLH migration guest.
pub fn mnemonic_migration_guest() -> Result<Vec<u8>, CoreError> {
    crate::pq_guest::mnemonic_migration_program_binary().map_err(prover_err)
}

#[allow(clippy::too_many_arguments)]
fn prove_with_mnemonic_guest(
    statement: u8,
    address: &[u8],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
    secret_kind: u8,
    secret: &[u8],
    passphrase: &[u8],
    path: &[u8],
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    validate_pq_alg_and_public(alg, pq_public)?;
    let elf = mnemonic_migration_guest()?;
    let pq_public_hash = key_commitment_hash(alg, pq_public);
    let env = ExecutorEnv::builder()
        .write(&statement)
        .map_err(prover_err)?
        .write(&address.to_vec())
        .map_err(prover_err)?
        .write(&alg)
        .map_err(prover_err)?
        .write(&pq_public_hash)
        .map_err(prover_err)?
        .write(&genesis_hash)
        .map_err(prover_err)?
        .write(&pq_public.to_vec())
        .map_err(prover_err)?
        .write(&secret_kind)
        .map_err(prover_err)?
        .write(&secret.to_vec())
        .map_err(prover_err)?
        .write(&passphrase.to_vec())
        .map_err(prover_err)?
        .write(&path.to_vec())
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    prove_in_memory(&elf, env).map(|(receipt, _)| receipt)
}

fn prover_err(error: impl std::fmt::Display) -> CoreError {
    CoreError::Crypto(format!("local PQ proof generation failed: {error}"))
}

/// Wrap the checked-in, Docker-reproducible mini-secret guest. A clean SDK
/// installation needs neither the guest toolchain nor a filesystem build tree.
pub fn migration_guest() -> Result<Vec<u8>, CoreError> {
    crate::pq_guest::migration_program_binary().map_err(prover_err)
}

fn require_production_proving() -> Result<(), CoreError> {
    match std::env::var_os("RISC0_DEV_MODE") {
        None => {}
        Some(value) if value.is_empty() || value == "0" => {}
        Some(_) => return Err(prover_err("RISC0_DEV_MODE must be unset, empty, or 0")),
    }
    for var in ["RISC0_DUMP_PATH", "RISC0_PPROF_OUT", "RISC0_WITGEN_DEBUG"] {
        if std::env::var_os(var).is_some_and(|value| !value.is_empty()) {
            return Err(prover_err(format!("{var} must be unset or empty")));
        }
    }
    Ok(())
}

fn succinct_receipt_bytes(receipt: Receipt) -> Result<Vec<u8>, CoreError> {
    if !matches!(receipt.inner, InnerReceipt::Succinct(_)) {
        return Err(prover_err(
            "local proving did not return a succinct receipt",
        ));
    }
    borsh::to_vec(&receipt).map_err(prover_err)
}

/// Execute and prove strictly in memory via `SimpleSegmentRef` so no witness data
/// (mini-secret or BIP-39 seed) is spilled to temporary segment files on disk.
fn prove_in_memory(elf: &[u8], env: ExecutorEnv<'static>) -> Result<(Vec<u8>, Vec<u8>), CoreError> {
    require_production_proving()?;
    let session = ExecutorImpl::from_elf(env, elf)
        .map_err(prover_err)?
        .run_with_callback(|segment| Ok(Box::new(SimpleSegmentRef::new(segment))))
        .map_err(prover_err)?;
    let prover = get_prover_server(&ProverOpts::composite()).map_err(prover_err)?;
    let info = prover
        .prove_session(&VerifierContext::default(), &session)
        .map_err(prover_err)?;
    let receipt = prover
        .compress(&ProverOpts::succinct(), &info.receipt)
        .map_err(prover_err)?;
    let image_id = risc0_binfmt::compute_image_id(elf).map_err(prover_err)?;
    receipt.verify(image_id).map_err(prover_err)?;
    let journal = receipt.journal.bytes.clone();
    Ok((succinct_receipt_bytes(receipt)?, journal))
}

/// Produce the Borsh succinct receipt consumed by `pallet_pq_keys::Risc0Verifier`
/// for either Sr25519 (`classical_scheme = 0`) or ordinary Substrate Ed25519
/// (`classical_scheme = 1`) mini-secrets.
pub fn prove_mini_secret_with_scheme(
    mini_secret: &[u8; 32],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
    classical_scheme: u8,
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    validate_pq_alg_and_public(alg, pq_public)?;
    let address = match classical_scheme {
        CLASSICAL_SR25519 => {
            sp_core::sr25519::Pair::from_seed_slice(mini_secret)
                .map_err(prover_err)?
                .public()
                .0
        }
        CLASSICAL_ED25519 => {
            sp_core::ed25519::Pair::from_seed_slice(mini_secret)
                .map_err(prover_err)?
                .public()
                .0
        }
        _ => return Err(prover_err("unsupported classical key scheme")),
    };
    if matches!(
        alg,
        KEY_ALG_SLH_DSA_SHAKE128S | KEY_ALG_HASHED_V1_SR25519 | KEY_ALG_HASHED_V1_ED25519
    ) {
        return prove_with_mnemonic_guest(
            classical_scheme,
            &address,
            alg,
            pq_public,
            genesis_hash,
            SECRET_KIND_RAW,
            mini_secret,
            &[],
            &[],
        );
    }
    let elf = migration_guest()?;
    let input = PublicInputs {
        address,
        scheme: classical_scheme,
        pq_scheme: alg,
        pq_public_hash: key_commitment_hash(alg, pq_public),
        genesis_hash,
    };
    let env = ExecutorEnv::builder()
        .write(&input)
        .map_err(prover_err)?
        .write(mini_secret)
        .map_err(prover_err)?
        .write(&pq_public)
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    prove_in_memory(&elf, env).map(|(receipt, _)| receipt)
}

/// Prove Substrate mnemonic + optional password (`///...`) + optional SURI path
/// (`//hard`, `/soft`) inside `pq-mnemonic-guest-r0` (PBKDF2 runs inside ZK!).
/// Supports P-384 rolling, ML-DSA-65, and SLH-DSA-SHAKE-128s.
#[allow(clippy::too_many_arguments)]
pub fn prove_substrate_mnemonic_migration(
    mnemonic: &str,
    password: &str,
    suri_path: &str,
    expected_address: Option<[u8; 32]>,
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
    classical_scheme: u8,
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    validate_pq_alg_and_public(alg, pq_public)?;
    let pass_opt = (!password.is_empty()).then_some(password);
    let derived = crate::keys::derive_substrate_suri_address(
        mnemonic,
        pass_opt,
        suri_path,
        classical_scheme,
    )?;
    if let Some(expected) = expected_address {
        if derived != expected {
            return Err(prover_err(
                "derived Substrate SURI address does not match expected address",
            ));
        }
    }
    prove_with_mnemonic_guest(
        classical_scheme,
        &derived,
        alg,
        pq_public,
        genesis_hash,
        SECRET_KIND_MNEMONIC,
        mnemonic.as_bytes(),
        password.as_bytes(),
        suri_path.as_bytes(),
    )
}

/// Produce the Borsh succinct receipt consumed by `pallet_pq_keys::Risc0Verifier`.
/// The mini-secret statement binds the Sr25519 classical key and the domain-separated,
/// algorithm-tagged commitment of the caller's public key. The proof does not
/// establish that this key is seed-recoverable.
/// All proving and compression execute locally on the host CPU.
pub fn migrate_proof(
    mini_secret: &[u8; 32],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    prove_mini_secret_with_scheme(mini_secret, alg, pq_public, genesis_hash, CLASSICAL_SR25519)
}

pub use crate::pq_guest::{RISC0_EVM_SEED_IMAGE_ID_HEX, RISC0_LEDGER_SEED_IMAGE_ID_HEX};

fn seed_guest(binary: &str, expected_id: &str) -> Result<Vec<u8>, CoreError> {
    crate::pq_guest::seed_program_binary(binary, expected_id).map_err(prover_err)
}

fn encode_path(path: &[u32]) -> Result<Vec<u8>, CoreError> {
    pq_seed_statement::derivation::try_validate_path(path).map_err(prover_err)?;
    Ok(path.iter().flat_map(|index| index.to_le_bytes()).collect())
}

pub fn prove_ledger_migration(
    seed: &[u8; 64],
    path: &[u32],
    address: [u8; 32],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    let derived = crate::keys::derive_ledger_address(seed, path)?;
    if derived != address {
        return Err(prover_err("derived Ledger address does not match target"));
    }
    validate_pq_alg_and_public(alg, pq_public)?;
    let path_bytes = encode_path(path)?;
    if matches!(
        alg,
        KEY_ALG_SLH_DSA_SHAKE128S | KEY_ALG_HASHED_V1_SR25519 | KEY_ALG_HASHED_V1_ED25519
    ) {
        return prove_with_mnemonic_guest(
            CLASSICAL_LEDGER_ED25519_BIP32,
            &address,
            alg,
            pq_public,
            genesis_hash,
            SECRET_KIND_RAW,
            seed,
            &[],
            &path_bytes,
        );
    }
    let elf = seed_guest("pq-ledger-guest-r0", RISC0_LEDGER_SEED_IMAGE_ID_HEX)?;
    let input = PublicInputs {
        address,
        scheme: CLASSICAL_LEDGER_ED25519_BIP32,
        pq_scheme: alg,
        pq_public_hash: key_commitment_hash(alg, pq_public),
        genesis_hash,
    };
    let env = ExecutorEnv::builder()
        .write(&input)
        .map_err(prover_err)?
        .write(&seed.as_slice())
        .map_err(prover_err)?
        .write(&path_bytes)
        .map_err(prover_err)?
        .write(&pq_public)
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    prove_in_memory(&elf, env).map(|(receipt, _)| receipt)
}

/// Prove a Ledger Ed25519 BIP-32 migration with BIP-39 PBKDF2 executed inside
/// `pq-mnemonic-guest-r0`. Supports P-384 rolling, ML-DSA-65, and SLH-DSA-SHAKE-128s.
pub fn prove_ledger_mnemonic_migration(
    mnemonic: &str,
    passphrase: &str,
    path: &[u32],
    address: [u8; 32],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    let seed = crate::keys::bip39_seed_from_mnemonic(mnemonic, passphrase)?;
    let derived = crate::keys::derive_ledger_address(&seed, path)?;
    if derived != address {
        return Err(prover_err("derived Ledger address does not match target"));
    }
    let path_bytes = encode_path(path)?;
    prove_with_mnemonic_guest(
        CLASSICAL_LEDGER_ED25519_BIP32,
        &address,
        alg,
        pq_public,
        genesis_hash,
        SECRET_KIND_MNEMONIC,
        mnemonic.as_bytes(),
        passphrase.as_bytes(),
        &path_bytes,
    )
}

pub fn prove_evm_migration(
    seed: &[u8; 64],
    path: &[u32],
    address: [u8; 20],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    let derived = crate::keys::derive_evm_address(seed, path)?;
    if derived != address {
        return Err(prover_err("derived EVM address does not match target"));
    }
    validate_pq_alg_and_public(alg, pq_public)?;
    let path_bytes = encode_path(path)?;
    if matches!(
        alg,
        KEY_ALG_SLH_DSA_SHAKE128S | KEY_ALG_HASHED_V1_SR25519 | KEY_ALG_HASHED_V1_ED25519
    ) {
        return prove_with_mnemonic_guest(
            CLASSICAL_EVM_SECP256K1_BIP32,
            &address,
            alg,
            pq_public,
            genesis_hash,
            SECRET_KIND_RAW,
            seed,
            &[],
            &path_bytes,
        );
    }
    let elf = seed_guest("pq-evm-guest-r0", RISC0_EVM_SEED_IMAGE_ID_HEX)?;
    let input = EvmPublicInputs {
        address,
        scheme: CLASSICAL_EVM_SECP256K1_BIP32,
        pq_scheme: alg,
        pq_public_hash: key_commitment_hash(alg, pq_public),
        genesis_hash,
    };
    let env = ExecutorEnv::builder()
        .write(&input)
        .map_err(prover_err)?
        .write(&seed.as_slice())
        .map_err(prover_err)?
        .write(&path_bytes)
        .map_err(prover_err)?
        .write(&pq_public)
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    prove_in_memory(&elf, env).map(|(receipt, _)| receipt)
}

/// Prove an EVM secp256k1 BIP-32 migration with BIP-39 PBKDF2 executed inside
/// `pq-mnemonic-guest-r0`. Supports P-384 rolling, ML-DSA-65, and SLH-DSA-SHAKE-128s.
pub fn prove_evm_mnemonic_migration(
    mnemonic: &str,
    passphrase: &str,
    path: &[u32],
    address: [u8; 20],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    let seed = crate::keys::bip39_seed_from_mnemonic(mnemonic, passphrase)?;
    let derived = crate::keys::derive_evm_address(&seed, path)?;
    if derived != address {
        return Err(prover_err("derived EVM address does not match target"));
    }
    let path_bytes = encode_path(path)?;
    prove_with_mnemonic_guest(
        CLASSICAL_EVM_SECP256K1_BIP32,
        &address,
        alg,
        pq_public,
        genesis_hash,
        SECRET_KIND_MNEMONIC,
        mnemonic.as_bytes(),
        passphrase.as_bytes(),
        &path_bytes,
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keys::PqMigrationKeypair;
    use borsh::BorshDeserialize;
    use risc0_zkvm::{FakeReceipt, Receipt};
    use std::fs;
    use std::sync::{Mutex, MutexGuard};

    static ENVIRONMENT: Mutex<()> = Mutex::new(());

    fn production_environment() -> MutexGuard<'static, ()> {
        ENVIRONMENT
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    // PROTECTED_REGRESSION: development-mode proving is not accepted by migration APIs; changes require explicit human approval.
    #[test]
    fn dev_mode_is_rejected_before_any_proving() {
        let _guard = production_environment();
        unsafe { std::env::set_var("RISC0_DEV_MODE", "1") };
        let error = migrate_proof(&[1; 32], KEY_ALG_ML_DSA_65, &[2; 1952], [3; 32]).unwrap_err();
        assert!(error.to_string().contains("RISC0_DEV_MODE"));
        unsafe { std::env::set_var("RISC0_DEV_MODE", "true") };
        assert!(migrate_proof(&[1; 32], KEY_ALG_ML_DSA_65, &[2; 1952], [3; 32]).is_err());
        for allowed in [Some("0"), Some(""), None] {
            match allowed {
                Some(value) => unsafe { std::env::set_var("RISC0_DEV_MODE", value) },
                None => unsafe { std::env::remove_var("RISC0_DEV_MODE") },
            }
            assert!(require_production_proving().is_ok());
        }
    }

    #[test]
    fn diagnostic_dump_and_profile_env_vars_are_rejected_before_proving() {
        let _guard = production_environment();
        for var in ["RISC0_DUMP_PATH", "RISC0_PPROF_OUT", "RISC0_WITGEN_DEBUG"] {
            unsafe { std::env::set_var(var, "/tmp/should-not-write") };
            let error =
                migrate_proof(&[1; 32], KEY_ALG_ML_DSA_65, &[2; 1952], [3; 32]).unwrap_err();
            assert!(
                error.to_string().contains(var),
                "expected error mentioning {var}, got {error}"
            );
            unsafe { std::env::set_var(var, "") };
            assert!(require_production_proving().is_ok());
            unsafe { std::env::remove_var(var) };
        }
    }

    #[test]
    fn unsupported_classical_scheme_and_non_hardened_ledger_path_return_error() {
        let _guard = production_environment();
        let err =
            prove_mini_secret_with_scheme(&[1; 32], KEY_ALG_P384_ROLLING, &[2; 49], [3; 32], 99)
                .unwrap_err();
        assert!(err.to_string().contains("classical"));
        let seed = [7u8; 64];
        assert!(prove_ledger_migration(
            &seed,
            &[44 | 0x8000_0000, 354 | 0x8000_0000, 0],
            [0; 32],
            KEY_ALG_ML_DSA_65,
            &[2; 1952],
            [3; 32]
        )
        .is_err());
    }

    // PROTECTED_REGRESSION: only succinct receipts may cross the host-to-runtime interface; changes require explicit human approval.
    #[test]
    fn non_succinct_receipt_is_not_serialized() {
        let _guard = production_environment();
        let receipt = Receipt::new(
            InnerReceipt::Fake(FakeReceipt::new(risc0_zkvm::ReceiptClaim::ok(
                RISC0_MIGRATION_IMAGE_ID,
                risc0_zkvm::MaybePruned::Value(vec![]),
            ))),
            vec![],
        );
        assert!(succinct_receipt_bytes(receipt).is_err());
    }

    /// Local CPU proving takes roughly two minutes on the original benchmark
    /// host. Run explicitly with `--ignored`; no remote prover is configured.
    /// The separate pallet verifier test consumes the exported receipt without
    /// unifying host borsh/std with the runtime's borsh/hashbrown feature.
    #[test]
    #[ignore = "local CPU proof; run explicitly"]
    fn fixture_mini_secret_receipt_passes_host_verifier() {
        let mini: [u8; 32] =
            hex::decode("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
                .unwrap()
                .try_into()
                .unwrap();
        let key = PqMigrationKeypair::from_mini_secret(&mini).unwrap();
        let alg = std::env::var("PQ_ALG").unwrap_or_else(|_| "1".into());
        let classical_scheme: u8 = std::env::var("PQ_CLASSICAL_SCHEME")
            .unwrap_or_else(|_| "0".into())
            .parse()
            .unwrap();
        let public = match alg.as_str() {
            "0" => crate::keys::P384RollingKeypair::from_pq_seed(&key.pq_seed_bytes(), 0)
                .public_key()
                .to_vec(),
            "1" => key.public_key().to_vec(),
            _ => panic!("PQ_ALG must be 0 (P-384 rolling) or 1 (ML-DSA-65)"),
        };
        let genesis = [0x42; 32];
        let started = std::time::Instant::now();
        let receipt = prove_mini_secret_with_scheme(
            &mini,
            alg.parse().unwrap(),
            &public,
            genesis,
            classical_scheme,
        )
        .unwrap();
        println!(
            "migrate_proof_seconds={:.3}",
            started.elapsed().as_secs_f64()
        );
        println!("receipt_bytes={}", receipt.len());
        let receipt = Receipt::try_from_slice(&receipt).unwrap();
        assert_eq!(receipt.journal.bytes.len(), 98);
        assert_eq!(receipt.journal.bytes.get(66..).unwrap(), &genesis);
        let mut wrong_journal = receipt.journal.bytes.clone();
        *wrong_journal.first_mut().unwrap() ^= 1;
        assert_ne!(wrong_journal, receipt.journal.bytes);
        let path = std::env::var("PQ_RECEIPT_PATH").unwrap_or_else(|_| {
            std::env::temp_dir()
                .join("bittensor-pq-migration-receipt.bin")
                .to_string_lossy()
                .into_owned()
        });
        fs::write(&path, borsh::to_vec(&receipt).unwrap()).unwrap();
        println!("receipt_path={path}");
        println!("journal_hex={}", hex::encode(&receipt.journal.bytes));
        if let Ok(journal_path) = std::env::var("PQ_JOURNAL_PATH") {
            fs::write(journal_path, &receipt.journal.bytes).unwrap();
        }
        if let Ok(public_path) = std::env::var("PQ_PUBLIC_PATH") {
            fs::write(public_path, &public).unwrap();
        }
    }

    #[test]
    #[ignore = "local CPU proof; run explicitly"]
    fn fixture_seed_receipts_pass_host_verifier() {
        let seed = crate::keys::bip39_seed_from_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            "",
        ).unwrap();
        let kind = std::env::var("PQ_KIND").unwrap_or_else(|_| "ledger".into());
        let (path, address, ledger) = match kind.as_str() {
            "ledger" => {
                let p = crate::keys::ledger_path(0, 0).unwrap();
                let addr = crate::keys::derive_ledger_address(&seed, &p)
                    .unwrap()
                    .to_vec();
                (p, addr, true)
            }
            "evm" => {
                let p = crate::keys::default_evm_path(0).unwrap();
                let addr = crate::keys::derive_evm_address(&seed, &p).unwrap().to_vec();
                (p, addr, false)
            }
            _ => panic!("PQ_KIND must be ledger or evm"),
        };
        let public = if ledger {
            crate::keys::ledger_pq_keypair(&seed, &path)
                .unwrap()
                .public_key()
                .to_vec()
        } else {
            crate::keys::evm_pq_keypair(&seed, &path)
                .unwrap()
                .public_key()
                .to_vec()
        };
        let started = std::time::Instant::now();
        let receipt = if ledger {
            let address: [u8; 32] = address.try_into().unwrap();
            prove_ledger_migration(
                &seed,
                &path,
                address,
                KEY_ALG_ML_DSA_65,
                &public,
                [0x42; 32],
            )
        } else {
            let address: [u8; 20] = address.try_into().unwrap();
            prove_evm_migration(
                &seed,
                &path,
                address,
                KEY_ALG_ML_DSA_65,
                &public,
                [0x42; 32],
            )
        }
        .unwrap();
        println!(
            "{kind}_proof_seconds={:.3}",
            started.elapsed().as_secs_f64()
        );
        println!("receipt_bytes={}", receipt.len());
        let receipt = Receipt::try_from_slice(&receipt).unwrap();
        let expected_len = if ledger { 98 } else { 86 };
        assert_eq!(receipt.journal.bytes.len(), expected_len);
        let journal = receipt.journal.bytes.clone();
        assert_eq!(journal.get(expected_len - 32..).unwrap(), &[0x42; 32]);
        let hash_offset = expected_len - 64;
        assert_eq!(
            journal.get(hash_offset..hash_offset + 32).unwrap(),
            key_commitment_hash(KEY_ALG_ML_DSA_65, &public)
        );
        fs::write(
            std::env::var("PQ_RECEIPT_PATH").unwrap(),
            borsh::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        fs::write(std::env::var("PQ_JOURNAL_PATH").unwrap(), journal).unwrap();
        fs::write(std::env::var("PQ_PUBLIC_PATH").unwrap(), public).unwrap();
    }

    #[test]
    fn seed_provers_refuse_wrong_addresses_before_guest_loading() {
        let seed = crate::keys::bip39_seed_from_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            "",
        ).unwrap();
        let public = [7; 1952];
        assert!(prove_ledger_migration(
            &seed,
            &crate::keys::ledger_path(0, 0).unwrap(),
            [0; 32],
            KEY_ALG_ML_DSA_65,
            &public,
            [0x42; 32]
        )
        .is_err());
        assert!(prove_evm_migration(
            &seed,
            &crate::keys::default_evm_path(0).unwrap(),
            [0; 20],
            KEY_ALG_ML_DSA_65,
            &public,
            [0x42; 32]
        )
        .is_err());
    }

    #[test]
    fn mnemonic_guest_executes_suri_slh_ledger_and_evm_in_zkvm_executor() {
        let elf = mnemonic_migration_guest().unwrap();
        let phrase = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
        let slh_pub = crate::keys::SlhPqMigrationKeypair::from_mini_secret(&[7u8; 32])
            .public_key()
            .to_vec();
        let slh_hash = key_commitment_hash(KEY_ALG_SLH_DSA_SHAKE128S, &slh_pub);
        let genesis = [0x33u8; 32];

        // 1. Sr25519 mnemonic + SURI hard/soft path + password + SLH-DSA-SHAKE-128s.
        let sr_addr = crate::keys::derive_substrate_suri_address(
            phrase,
            Some("secret-pw"),
            "//Alice/soft//0",
            CLASSICAL_SR25519,
        )
        .unwrap();
        let env = ExecutorEnv::builder()
            .write(&CLASSICAL_SR25519)
            .unwrap()
            .write(&sr_addr.to_vec())
            .unwrap()
            .write(&KEY_ALG_SLH_DSA_SHAKE128S)
            .unwrap()
            .write(&slh_hash)
            .unwrap()
            .write(&genesis)
            .unwrap()
            .write(&slh_pub)
            .unwrap()
            .write(&SECRET_KIND_MNEMONIC)
            .unwrap()
            .write(&phrase.as_bytes().to_vec())
            .unwrap()
            .write(&b"secret-pw".to_vec())
            .unwrap()
            .write(&b"//Alice/soft//0".to_vec())
            .unwrap()
            .build()
            .unwrap();
        let session = ExecutorImpl::from_elf(env, &elf).unwrap().run().unwrap();
        let journal = session.journal.unwrap().bytes;
        assert_eq!(journal.len(), 98);
        assert_eq!(journal.get(..32), Some(sr_addr.as_slice()));
        assert_eq!(journal.get(32), Some(&CLASSICAL_SR25519));
        assert_eq!(journal.get(33), Some(&KEY_ALG_SLH_DSA_SHAKE128S));
        assert_eq!(journal.get(34..66), Some(slh_hash.as_slice()));
        assert_eq!(journal.get(66..98), Some(genesis.as_slice()));

        // 2. Ed25519 mnemonic + SURI hard path + SLH-DSA-SHAKE-128s.
        let ed_addr =
            crate::keys::derive_substrate_suri_address(phrase, None, "//Alice", CLASSICAL_ED25519)
                .unwrap();
        let env = ExecutorEnv::builder()
            .write(&CLASSICAL_ED25519)
            .unwrap()
            .write(&ed_addr.to_vec())
            .unwrap()
            .write(&KEY_ALG_SLH_DSA_SHAKE128S)
            .unwrap()
            .write(&slh_hash)
            .unwrap()
            .write(&genesis)
            .unwrap()
            .write(&slh_pub)
            .unwrap()
            .write(&SECRET_KIND_MNEMONIC)
            .unwrap()
            .write(&phrase.as_bytes().to_vec())
            .unwrap()
            .write(&Vec::<u8>::new())
            .unwrap()
            .write(&b"//Alice".to_vec())
            .unwrap()
            .build()
            .unwrap();
        let session = ExecutorImpl::from_elf(env, &elf).unwrap().run().unwrap();
        let journal = session.journal.unwrap().bytes;
        assert_eq!(journal.len(), 98);
        assert_eq!(journal.get(..32), Some(ed_addr.as_slice()));
        assert_eq!(journal.get(32), Some(&CLASSICAL_ED25519));
        assert_eq!(journal.get(33), Some(&KEY_ALG_SLH_DSA_SHAKE128S));

        // 3. EVM mnemonic (in-guest PBKDF2) + SLH-DSA-SHAKE-128s.
        let evm_seed = crate::keys::bip39_seed_from_mnemonic(phrase, "evm-pass").unwrap();
        let evm_path = crate::keys::default_evm_path(0).unwrap();
        let evm_addr = crate::keys::derive_evm_address(&evm_seed, &evm_path).unwrap();
        let env = ExecutorEnv::builder()
            .write(&CLASSICAL_EVM_SECP256K1_BIP32)
            .unwrap()
            .write(&evm_addr.to_vec())
            .unwrap()
            .write(&KEY_ALG_SLH_DSA_SHAKE128S)
            .unwrap()
            .write(&slh_hash)
            .unwrap()
            .write(&genesis)
            .unwrap()
            .write(&slh_pub)
            .unwrap()
            .write(&SECRET_KIND_MNEMONIC)
            .unwrap()
            .write(&phrase.as_bytes().to_vec())
            .unwrap()
            .write(&b"evm-pass".to_vec())
            .unwrap()
            .write(&encode_path(&evm_path).unwrap())
            .unwrap()
            .build()
            .unwrap();
        let session = ExecutorImpl::from_elf(env, &elf).unwrap().run().unwrap();
        let journal = session.journal.unwrap().bytes;
        assert_eq!(journal.len(), 86);
        assert_eq!(journal.get(..20), Some(evm_addr.as_slice()));
        assert_eq!(journal.get(20), Some(&CLASSICAL_EVM_SECP256K1_BIP32));
        assert_eq!(journal.get(21), Some(&KEY_ALG_SLH_DSA_SHAKE128S));
    }

    #[test]
    #[ignore = "local CPU proof (~15s); run explicitly"]
    fn real_mnemonic_guest_slh_succinct_proof_verifies_locally() {
        let _guard = production_environment();
        let mini = [7u8; 32];
        let slh_pub = crate::keys::SlhPqMigrationKeypair::from_mini_secret(&mini)
            .public_key()
            .to_vec();
        let genesis = [0x33u8; 32];
        let expected_addr: [u8; 32] = sp_core::sr25519::Pair::from_seed_slice(&mini)
            .unwrap()
            .public()
            .0;
        let receipt_bytes = prove_mini_secret_with_scheme(
            &mini,
            KEY_ALG_SLH_DSA_SHAKE128S,
            &slh_pub,
            genesis,
            CLASSICAL_SR25519,
        )
        .unwrap();
        let receipt = Receipt::try_from_slice(&receipt_bytes).unwrap();
        receipt
            .verify(risc0_zkvm::sha::Digest::from(
                RISC0_MNEMONIC_MIGRATION_IMAGE_ID,
            ))
            .unwrap();
        assert_eq!(receipt.journal.bytes.len(), 98);
        assert_eq!(
            receipt.journal.bytes.get(..32),
            Some(expected_addr.as_slice())
        );
        assert_eq!(receipt.journal.bytes.get(32), Some(&CLASSICAL_SR25519));
        assert_eq!(
            receipt.journal.bytes.get(33),
            Some(&KEY_ALG_SLH_DSA_SHAKE128S)
        );
    }

    #[test]
    #[ignore = "local CPU proof (in-guest PBKDF2); run explicitly"]
    fn real_mnemonic_suri_slh_succinct_proof_verifies_locally() {
        let _guard = production_environment();
        let phrase = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
        let slh_pub = crate::keys::SlhPqMigrationKeypair::from_mini_secret(&[7u8; 32])
            .public_key()
            .to_vec();
        let genesis = [0x33u8; 32];
        let expected_addr =
            crate::keys::derive_substrate_suri_address(phrase, None, "//Alice", CLASSICAL_SR25519)
                .unwrap();
        let receipt_bytes = prove_substrate_mnemonic_migration(
            phrase,
            "",
            "//Alice",
            Some(expected_addr),
            KEY_ALG_SLH_DSA_SHAKE128S,
            &slh_pub,
            genesis,
            CLASSICAL_SR25519,
        )
        .unwrap();
        let receipt = Receipt::try_from_slice(&receipt_bytes).unwrap();
        receipt
            .verify(risc0_zkvm::sha::Digest::from(
                RISC0_MNEMONIC_MIGRATION_IMAGE_ID,
            ))
            .unwrap();
        assert_eq!(receipt.journal.bytes.len(), 98);
        assert_eq!(
            receipt.journal.bytes.get(..32),
            Some(expected_addr.as_slice())
        );
        assert_eq!(receipt.journal.bytes.get(32), Some(&CLASSICAL_SR25519));
        assert_eq!(
            receipt.journal.bytes.get(33),
            Some(&KEY_ALG_SLH_DSA_SHAKE128S)
        );
    }

    #[test]
    fn mnemonic_guest_executes_hashed_v1_rotating_targets() {
        let elf = mnemonic_migration_guest().expect("mnemonic guest");
        let mini: [u8; 32] =
            hex::decode("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
                .unwrap()
                .try_into()
                .unwrap();
        let rotating_seed = crate::keys::derive_hashed_v1_migration_seed(&mini);
        let sr_addr: [u8; 32] = sp_core::sr25519::Pair::from_seed_slice(&mini)
            .unwrap()
            .public()
            .0;
        let sr_commit = crate::keys::Keypair::from_migrated_seed(
            &rotating_seed,
            sr_addr,
            crate::keys::CRYPTO_HASHED,
            42,
        )
        .unwrap()
        .hashed_commitment(0)
        .unwrap();
        let sr_hash = key_commitment_hash(KEY_ALG_HASHED_V1_SR25519, &sr_commit);
        let genesis = [0x42u8; 32];
        let env = ExecutorEnv::builder()
            .write(&CLASSICAL_SR25519)
            .unwrap()
            .write(&sr_addr.to_vec())
            .unwrap()
            .write(&KEY_ALG_HASHED_V1_SR25519)
            .unwrap()
            .write(&sr_hash)
            .unwrap()
            .write(&genesis)
            .unwrap()
            .write(&sr_commit.to_vec())
            .unwrap()
            .write(&SECRET_KIND_RAW)
            .unwrap()
            .write(&mini.to_vec())
            .unwrap()
            .write(&Vec::<u8>::new())
            .unwrap()
            .write(&Vec::<u8>::new())
            .unwrap()
            .build()
            .unwrap();
        let session = ExecutorImpl::from_elf(env, &elf).unwrap().run().unwrap();
        let journal = session.journal.unwrap().bytes;
        assert_eq!(journal.len(), 98);
        assert_eq!(journal.get(..32), Some(sr_addr.as_slice()));
        assert_eq!(journal.get(32), Some(&CLASSICAL_SR25519));
        assert_eq!(journal.get(33), Some(&KEY_ALG_HASHED_V1_SR25519));
        assert_eq!(journal.get(34..66), Some(sr_hash.as_slice()));
        assert_eq!(journal.get(66..98), Some(genesis.as_slice()));
    }

    #[test]
    #[ignore = "regenerates real succinct HashedV1 fixtures (~2 min); run explicitly"]
    fn regenerate_hashed_v1_fixtures() {
        let _guard = production_environment();
        let fixtures_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../pallets/pq-keys/src/fixtures");
        let genesis = [0x42u8; 32];
        let mini: [u8; 32] =
            hex::decode("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
                .unwrap()
                .try_into()
                .unwrap();
        let rotating_seed = crate::keys::derive_hashed_v1_migration_seed(&mini);

        // 1. Sr25519 mini-secret -> HashedV1 Sr25519
        let sr_addr: [u8; 32] = sp_core::sr25519::Pair::from_seed_slice(&mini)
            .unwrap()
            .public()
            .0;
        let sr_kp = crate::keys::Keypair::from_migrated_seed(
            &rotating_seed,
            sr_addr,
            crate::keys::CRYPTO_HASHED,
            42,
        )
        .unwrap();
        let sr_desc = sr_kp.hashed_descriptor().unwrap().to_vec();
        let sr_commit = sr_kp.hashed_commitment(0).unwrap();
        let sr_receipt = prove_mini_secret_with_scheme(
            &mini,
            KEY_ALG_HASHED_V1_SR25519,
            &sr_commit,
            genesis,
            CLASSICAL_SR25519,
        )
        .unwrap();
        let sr_parsed = Receipt::try_from_slice(&sr_receipt).unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-mini-secret-succinct.borsh"),
            &sr_receipt,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-mini-secret-journal.bin"),
            &sr_parsed.journal.bytes,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-mini-secret-descriptor.bin"),
            &sr_desc,
        )
        .unwrap();

        // 2. Ed25519 mini-secret -> HashedV1 Ed25519
        let ed_addr: [u8; 32] = sp_core::ed25519::Pair::from_seed_slice(&mini)
            .unwrap()
            .public()
            .0;
        let ed_kp = crate::keys::Keypair::from_migrated_seed(
            &rotating_seed,
            ed_addr,
            crate::keys::CRYPTO_HASHED_ED25519,
            42,
        )
        .unwrap();
        let ed_desc = ed_kp.hashed_descriptor().unwrap().to_vec();
        let ed_commit = ed_kp.hashed_commitment(0).unwrap();
        let ed_receipt = prove_mini_secret_with_scheme(
            &mini,
            KEY_ALG_HASHED_V1_ED25519,
            &ed_commit,
            genesis,
            CLASSICAL_ED25519,
        )
        .unwrap();
        let ed_parsed = Receipt::try_from_slice(&ed_receipt).unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-ed25519-succinct.borsh"),
            &ed_receipt,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-ed25519-journal.bin"),
            &ed_parsed.journal.bytes,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-ed25519-descriptor.bin"),
            &ed_desc,
        )
        .unwrap();

        // 3. Ledger BIP32-Ed25519 -> HashedV1 Sr25519
        let abandon = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let bip39_seed = crate::keys::bip39_seed_from_mnemonic(abandon, "").unwrap();
        let ledger_path = crate::keys::parse_bip32_path("m/44'/354'/0'/0'/0'").unwrap();
        let ledger_addr = crate::keys::derive_ledger_address(&bip39_seed, &ledger_path).unwrap();
        let ledger_rot_seed =
            crate::keys::derive_ledger_hashed_v1_seed(&bip39_seed, &ledger_path).unwrap();
        let ledger_kp = crate::keys::Keypair::from_migrated_seed(
            &ledger_rot_seed,
            ledger_addr,
            crate::keys::CRYPTO_HASHED,
            42,
        )
        .unwrap();
        let ledger_desc = ledger_kp.hashed_descriptor().unwrap().to_vec();
        let ledger_commit = ledger_kp.hashed_commitment(0).unwrap();
        let ledger_receipt = prove_ledger_migration(
            &bip39_seed,
            &ledger_path,
            ledger_addr,
            KEY_ALG_HASHED_V1_SR25519,
            &ledger_commit,
            genesis,
        )
        .unwrap();
        let ledger_parsed = Receipt::try_from_slice(&ledger_receipt).unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-ledger-succinct.borsh"),
            &ledger_receipt,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-ledger-journal.bin"),
            &ledger_parsed.journal.bytes,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-ledger-descriptor.bin"),
            &ledger_desc,
        )
        .unwrap();

        // 4. EVM secp256k1 -> HashedV1 Sr25519
        let evm_path = crate::keys::default_evm_path(0).unwrap();
        let evm_addr = crate::keys::derive_evm_address(&bip39_seed, &evm_path).unwrap();
        let evm_mapped = crate::keys::mapped_evm_account(&evm_addr);
        let evm_rot_seed = crate::keys::derive_evm_hashed_v1_seed(&bip39_seed, &evm_path).unwrap();
        let evm_kp = crate::keys::Keypair::from_migrated_seed(
            &evm_rot_seed,
            evm_mapped,
            crate::keys::CRYPTO_HASHED,
            42,
        )
        .unwrap();
        let evm_desc = evm_kp.hashed_descriptor().unwrap().to_vec();
        let evm_commit = evm_kp.hashed_commitment(0).unwrap();
        let evm_receipt = prove_evm_migration(
            &bip39_seed,
            &evm_path,
            evm_addr,
            KEY_ALG_HASHED_V1_SR25519,
            &evm_commit,
            genesis,
        )
        .unwrap();
        let evm_parsed = Receipt::try_from_slice(&evm_receipt).unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-evm-succinct.borsh"),
            &evm_receipt,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-evm-journal.bin"),
            &evm_parsed.journal.bytes,
        )
        .unwrap();
        std::fs::write(
            fixtures_dir.join("r0-hashed-v1-evm-descriptor.bin"),
            &evm_desc,
        )
        .unwrap();
    }
}
