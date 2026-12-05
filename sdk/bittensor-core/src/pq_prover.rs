//! Host-only local proving for the pinned RISC Zero migration statement.
//! No prover network, RPC transport, or submission client is used here.

use pq_statement::{classical_public, pq_public_hash, PublicInputs};
use risc0_zkvm::{get_prover_server, ExecutorEnv, ProverOpts};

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

/// Produce the Borsh succinct receipt consumed by `pallet_pq_keys::Risc0Verifier`.
/// The PQ public key is a public input committed by hash; it is not derived in
/// the guest. All proving and compression execute locally on the host CPU.
pub fn migrate_proof(
    mini_secret: &[u8; 32],
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    if pq_public.len() != pq_statement::PQ_PUBLIC_LEN {
        return Err(prover_err("PQ public key must be exactly 1952 bytes"));
    }
    let elf = migration_guest()?;
    let input = PublicInputs {
        address: classical_public(mini_secret, pq_statement::CLASSICAL_SR25519),
        scheme: pq_statement::CLASSICAL_SR25519,
        pq_scheme: pq_statement::PQ_SCHEME_ML_DSA_65,
        pq_public_hash: pq_public_hash(pq_public),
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
    let prover = get_prover_server(&ProverOpts::composite()).map_err(prover_err)?;
    let info = prover.prove(env, &elf).map_err(prover_err)?;
    let receipt = prover
        .compress(&ProverOpts::succinct(), &info.receipt)
        .map_err(prover_err)?;
    let image_id = risc0_binfmt::compute_image_id(&elf).map_err(prover_err)?;
    receipt.verify(image_id).map_err(prover_err)?;
    borsh::to_vec(&receipt).map_err(prover_err)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keys::PqMigrationKeypair;
    use borsh::BorshDeserialize;
    use risc0_zkvm::Receipt;
    use std::fs;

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
        let genesis = [0x42; 32];
        let started = std::time::Instant::now();
        let receipt = migrate_proof(&mini, key.public_key(), genesis).unwrap();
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
    }
}
