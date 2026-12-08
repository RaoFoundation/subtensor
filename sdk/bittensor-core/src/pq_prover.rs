//! Host-only local proving for the pinned RISC Zero migration statement.
//! No prover network, RPC transport, or submission client is used here.

use pq_seed_statement::{
    key_commitment_hash, EvmPublicInputs, PublicInputs, CLASSICAL_EVM_SECP256K1_BIP32,
    CLASSICAL_LEDGER_ED25519_BIP32, CLASSICAL_SR25519, KEY_ALG_ML_DSA_65, KEY_ALG_P384_ROLLING,
};
use risc0_zkvm::{get_prover_server, ExecutorEnv, InnerReceipt, ProverOpts, Receipt};
use sp_core::Pair;

use crate::error::CoreError;
pub use crate::pq_guest::{RISC0_MIGRATION_IMAGE_ID, RISC0_MIGRATION_IMAGE_ID_HEX};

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
        None => Ok(()),
        Some(value) if value.is_empty() || value == "0" => Ok(()),
        Some(_) => Err(prover_err("RISC0_DEV_MODE must be unset, empty, or 0")),
    }
}

fn succinct_receipt_bytes(receipt: Receipt) -> Result<Vec<u8>, CoreError> {
    if !matches!(receipt.inner, InnerReceipt::Succinct(_)) {
        return Err(prover_err(
            "local proving did not return a succinct receipt",
        ));
    }
    borsh::to_vec(&receipt).map_err(prover_err)
}

struct PrivateSegmentDir(std::path::PathBuf);

impl PrivateSegmentDir {
    fn create() -> Result<Self, CoreError> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(prover_err)?;
        let mut name = String::from("bt-pq-segments-");
        for byte in nonce {
            use std::fmt::Write as _;
            let _ = write!(&mut name, "{byte:02x}");
        }
        let path = std::env::temp_dir().join(name);
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(prover_err)?;
        Ok(Self(path))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for PrivateSegmentDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Produce the Borsh succinct receipt consumed by `pallet_pq_keys::Risc0Verifier`.
/// The mini-secret statement binds the classical key and the domain-separated,
/// algorithm-tagged commitment of the caller's public key. The proof does not
/// establish that this key is seed-recoverable.
/// All proving and compression execute locally on the host CPU.
pub fn migrate_proof(
    mini_secret: &[u8; 32],
    alg: u8,
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    require_production_proving()?;
    if (alg == KEY_ALG_ML_DSA_65 && pq_public.len() != 1952)
        || (alg == KEY_ALG_P384_ROLLING && pq_public.len() != 49)
        || alg > KEY_ALG_ML_DSA_65
    {
        return Err(prover_err(
            "unsupported key algorithm or invalid public key length",
        ));
    }
    let elf = migration_guest()?;
    let public = sp_core::sr25519::Pair::from_seed_slice(mini_secret)
        .map_err(prover_err)?
        .public();
    let input = PublicInputs {
        address: public.0,
        scheme: CLASSICAL_SR25519,
        pq_scheme: alg,
        pq_public_hash: key_commitment_hash(alg, pq_public),
        genesis_hash,
    };
    let segment_dir = PrivateSegmentDir::create()?;
    let env = ExecutorEnv::builder()
        .segment_path(segment_dir.path())
        .write(&input)
        .map_err(prover_err)?
        .write(mini_secret)
        .map_err(prover_err)?
        .write(&pq_public)
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    let prover = get_prover_server(&ProverOpts::composite()).map_err(prover_err)?;
    let info = prover.prove(env, &elf).map_err(prover_err)?;
    let receipt = prover
        .compress(&ProverOpts::succinct(), &info.receipt)
        .map_err(prover_err)?;
    let image_id = risc0_binfmt::compute_image_id(&elf).map_err(prover_err)?;
    receipt.verify(image_id).map_err(prover_err)?;
    succinct_receipt_bytes(receipt)
}

pub use crate::pq_guest::{RISC0_EVM_SEED_IMAGE_ID_HEX, RISC0_LEDGER_SEED_IMAGE_ID_HEX};

fn seed_guest(binary: &str, expected_id: &str) -> Result<Vec<u8>, CoreError> {
    crate::pq_guest::seed_program_binary(binary, expected_id).map_err(prover_err)
}

fn encode_path(path: &[u32]) -> Result<Vec<u8>, CoreError> {
    pq_seed_statement::derivation::validate_path(path);
    Ok(path.iter().flat_map(|index| index.to_le_bytes()).collect())
}

fn prove_seed(elf: &[u8], env: ExecutorEnv<'static>) -> Result<(Vec<u8>, Vec<u8>), CoreError> {
    require_production_proving()?;
    let prover = get_prover_server(&ProverOpts::composite()).map_err(prover_err)?;
    let info = prover.prove(env, elf).map_err(prover_err)?;
    let receipt = prover
        .compress(&ProverOpts::succinct(), &info.receipt)
        .map_err(prover_err)?;
    let image_id = risc0_binfmt::compute_image_id(elf).map_err(prover_err)?;
    receipt.verify(image_id).map_err(prover_err)?;
    let journal = receipt.journal.bytes.clone();
    Ok((succinct_receipt_bytes(receipt)?, journal))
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
    let derived = crate::keys::derive_ledger_address(seed, path);
    if derived != address {
        return Err(prover_err("derived Ledger address does not match target"));
    }
    if (alg == KEY_ALG_ML_DSA_65 && pq_public.len() != 1952)
        || (alg == KEY_ALG_P384_ROLLING && pq_public.len() != 49)
        || alg > KEY_ALG_ML_DSA_65
    {
        return Err(prover_err(
            "unsupported key algorithm or invalid public key length",
        ));
    }
    let elf = seed_guest("pq-ledger-guest-r0", RISC0_LEDGER_SEED_IMAGE_ID_HEX)?;
    let input = PublicInputs {
        address,
        scheme: CLASSICAL_LEDGER_ED25519_BIP32,
        pq_scheme: alg,
        pq_public_hash: key_commitment_hash(alg, pq_public),
        genesis_hash,
    };
    let segment_dir = PrivateSegmentDir::create()?;
    let env = ExecutorEnv::builder()
        .segment_path(segment_dir.path())
        .write(&input)
        .map_err(prover_err)?
        .write(&seed.as_slice())
        .map_err(prover_err)?
        .write(&encode_path(path)?)
        .map_err(prover_err)?
        .write(&pq_public)
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    prove_seed(&elf, env).map(|(receipt, _)| receipt)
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
    let derived = crate::keys::derive_evm_address(seed, path);
    if derived != address {
        return Err(prover_err("derived EVM address does not match target"));
    }
    if (alg == KEY_ALG_ML_DSA_65 && pq_public.len() != 1952)
        || (alg == KEY_ALG_P384_ROLLING && pq_public.len() != 49)
        || alg > KEY_ALG_ML_DSA_65
    {
        return Err(prover_err(
            "unsupported key algorithm or invalid public key length",
        ));
    }
    let elf = seed_guest("pq-evm-guest-r0", RISC0_EVM_SEED_IMAGE_ID_HEX)?;
    let input = EvmPublicInputs {
        address,
        scheme: CLASSICAL_EVM_SECP256K1_BIP32,
        pq_scheme: alg,
        pq_public_hash: key_commitment_hash(alg, pq_public),
        genesis_hash,
    };
    let segment_dir = PrivateSegmentDir::create()?;
    let env = ExecutorEnv::builder()
        .segment_path(segment_dir.path())
        .write(&input)
        .map_err(prover_err)?
        .write(&seed.as_slice())
        .map_err(prover_err)?
        .write(&encode_path(path)?)
        .map_err(prover_err)?
        .write(&pq_public)
        .map_err(prover_err)?
        .build()
        .map_err(prover_err)?;
    prove_seed(&elf, env).map(|(receipt, _)| receipt)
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
        let public = match alg.as_str() {
            "0" => crate::keys::P384RollingKeypair::from_mini_secret(&key.pq_seed_bytes(), 0)
                .public_key()
                .to_vec(),
            "1" => key.public_key().to_vec(),
            _ => panic!("PQ_ALG must be 0 (P-384 rolling) or 1 (ML-DSA-65)"),
        };
        let genesis = [0x42; 32];
        let started = std::time::Instant::now();
        let receipt = migrate_proof(&mini, alg.parse().unwrap(), &public, genesis).unwrap();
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
            "ledger" => (
                crate::keys::ledger_path(0, 0),
                crate::keys::derive_ledger_address(&seed, &crate::keys::ledger_path(0, 0)).to_vec(),
                true,
            ),
            "evm" => (
                crate::keys::default_evm_path(0),
                crate::keys::derive_evm_address(&seed, &crate::keys::default_evm_path(0)).to_vec(),
                false,
            ),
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
        let hash_offset = expected_len - 34;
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
            &crate::keys::ledger_path(0, 0),
            [0; 32],
            KEY_ALG_ML_DSA_65,
            &public,
            [0x42; 32]
        )
        .is_err());
        assert!(prove_evm_migration(
            &seed,
            &crate::keys::default_evm_path(0),
            [0; 20],
            KEY_ALG_ML_DSA_65,
            &public,
            [0x42; 32]
        )
        .is_err());
    }
}
