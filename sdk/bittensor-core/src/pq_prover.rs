//! Host-only local proving for the pinned RISC Zero migration statement.
//! No prover network, RPC transport, or submission client is used here.

use std::{fs, path::Path};

use pq_statement::{classical_public, pq_public_hash, EvmPublicInputs, PublicInputs};
use risc0_zkvm::{get_prover_server, ExecutorEnv, ProverOpts};

use crate::error::CoreError;

pub const RISC0_MIGRATION_IMAGE_ID: [u8; 32] = [
    0x63, 0xf3, 0x6e, 0x60, 0x4d, 0x0d, 0x78, 0xd9, 0x79, 0xc0, 0x55, 0x4f, 0x66, 0xdc, 0x6c, 0xaa,
    0x65, 0xf4, 0xc6, 0x9c, 0x58, 0xf7, 0xcb, 0xad, 0x15, 0x4e, 0xe5, 0x62, 0xe0, 0x51, 0x43, 0xa7,
];
pub const RISC0_MIGRATION_IMAGE_ID_HEX: &str =
    "63f36e604d0d78d979c0554f66dc6caa65f4c69c58f7cbad154ee562e05143a7";

fn prover_err(error: impl std::fmt::Display) -> CoreError {
    CoreError::Crypto(format!("local PQ proof generation failed: {error}"))
}

/// Read and wrap the independently rebuilt C-only mini-secret guest. Its image
/// ID must match the production verifier before any expensive proving begins.
pub fn migration_guest() -> Result<Vec<u8>, CoreError> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../tools/pq-migration-prover/guest/target/riscv32im-risc0-zkvm-elf/release/pq-guest-r0",
    );
    let elf = fs::read(&path).map_err(|error| {
        prover_err(format!(
            "read pinned guest {}: {error}; run tools/pq-migration-prover/build-guest.sh",
            path.display()
        ))
    })?;
    let elf = risc0_binfmt::ProgramBinary::new(&elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    let image_id = risc0_binfmt::compute_image_id(&elf).map_err(prover_err)?;
    if image_id.to_string() != RISC0_MIGRATION_IMAGE_ID_HEX {
        return Err(prover_err(format!(
            "guest image ID {image_id} differs from pinned {RISC0_MIGRATION_IMAGE_ID_HEX}"
        )));
    }
    Ok(elf)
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

pub const RISC0_LEDGER_IMAGE_ID_HEX: &str =
    "1ea5ae5b311a94d05bebf2242ebc08d03ce03796e0d9513e4cf94e3e1cced6fa";
pub const RISC0_EVM_IMAGE_ID_HEX: &str =
    "5e9598e23c26e575ddd3b516a13dafef2071d6c9c0428edb54aa26989567b127";

fn seed_guest(binary: &str, expected_id: &str) -> Result<Vec<u8>, CoreError> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/pq-migration-prover/guest/target/riscv32im-risc0-zkvm-elf/release")
        .join(binary);
    let elf = fs::read(&path).map_err(|error| {
        prover_err(format!(
            "read guest {}: {error}; run tools/pq-migration-prover/build-guest.sh",
            path.display()
        ))
    })?;
    let elf = risc0_binfmt::ProgramBinary::new(&elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    let image_id = risc0_binfmt::compute_image_id(&elf).map_err(prover_err)?;
    if image_id.to_string() != expected_id {
        return Err(prover_err(format!(
            "guest image ID {image_id} differs from pinned {expected_id}"
        )));
    }
    Ok(elf)
}

fn encode_path(path: &[u32]) -> Result<Vec<u8>, CoreError> {
    pq_statement::derivation::validate_path(path);
    Ok(path.iter().flat_map(|index| index.to_le_bytes()).collect())
}

fn prove_seed(elf: &[u8], env: ExecutorEnv<'static>) -> Result<(Vec<u8>, Vec<u8>), CoreError> {
    let prover = get_prover_server(&ProverOpts::composite()).map_err(prover_err)?;
    let info = prover.prove(env, elf).map_err(prover_err)?;
    let receipt = prover
        .compress(&ProverOpts::succinct(), &info.receipt)
        .map_err(prover_err)?;
    let image_id = risc0_binfmt::compute_image_id(elf).map_err(prover_err)?;
    receipt.verify(image_id).map_err(prover_err)?;
    let journal = receipt.journal.bytes.clone();
    Ok((borsh::to_vec(&receipt).map_err(prover_err)?, journal))
}

pub fn prove_ledger_migration(
    seed: &[u8; 64],
    path: &[u32],
    address: [u8; 32],
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    let derived = crate::keys::derive_ledger_address(seed, path);
    if derived != address {
        return Err(prover_err("derived Ledger address does not match target"));
    }
    if pq_public.len() != pq_statement::PQ_PUBLIC_LEN {
        return Err(prover_err("PQ public key must be exactly 1952 bytes"));
    }
    let elf = seed_guest("pq-ledger-guest-r0", RISC0_LEDGER_IMAGE_ID_HEX)?;
    let input = PublicInputs {
        address,
        scheme: pq_statement::CLASSICAL_LEDGER_ED25519_BIP32,
        pq_scheme: pq_statement::PQ_SCHEME_ML_DSA_65,
        pq_public_hash: pq_public_hash(pq_public),
        genesis_hash,
    };
    let env = ExecutorEnv::builder()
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
    pq_public: &[u8],
    genesis_hash: [u8; 32],
) -> Result<Vec<u8>, CoreError> {
    let derived = crate::keys::derive_evm_address(seed, path);
    if derived != address {
        return Err(prover_err("derived EVM address does not match target"));
    }
    if pq_public.len() != pq_statement::PQ_PUBLIC_LEN {
        return Err(prover_err("PQ public key must be exactly 1952 bytes"));
    }
    let elf = seed_guest("pq-evm-guest-r0", RISC0_EVM_IMAGE_ID_HEX)?;
    let input = EvmPublicInputs {
        address,
        scheme: pq_statement::CLASSICAL_EVM_SECP256K1_BIP32,
        pq_scheme: pq_statement::PQ_SCHEME_ML_DSA_65,
        pq_public_hash: pq_public_hash(pq_public),
        genesis_hash,
    };
    let env = ExecutorEnv::builder()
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
    use risc0_zkvm::Receipt;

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
            &public,
            [0x42; 32]
        )
        .is_err());
        assert!(prove_evm_migration(
            &seed,
            &crate::keys::default_evm_path(0),
            [0; 20],
            &public,
            [0x42; 32]
        )
        .is_err());
    }
}
