//! Local guest execution/proving benchmark and public-fixture generator.
//! Test mnemonic only; never accepts secret material from argv.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
use bittensor_core::keys;
use borsh::BorshDeserialize;
use pq_seed_statement::{key_commitment_hash, EvmPublicInputs, PublicInputs};
use risc0_zkvm::{get_prover_server, ExecutorEnv, ExecutorImpl, ProverOpts, VerifierContext};
use std::{fs, path::Path, time::Instant};

const MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn main() {
    let kind_selector = std::env::args().nth(1).unwrap_or_else(|| "both".into());
    let execute_only = std::env::args().any(|arg| arg == "--execute-only");
    let image_ids_only = std::env::args().any(|arg| arg == "--image-ids-only");
    let write_fixtures = std::env::args().any(|arg| arg == "--write-fixtures");
    let seed = keys::bip39_seed_from_mnemonic(MNEMONIC, "").unwrap();
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pallets/pq-keys/src/fixtures");
    for kind in ["mini-secret", "ledger", "evm"] {
        if kind_selector != "both"
            && kind_selector != kind
            && !(kind_selector == "mini-secret-verify" && kind == "mini-secret")
            && !(kind_selector == "seed" && kind != "mini-secret")
        {
            continue;
        }
        if kind == "mini-secret" || image_ids_only && kind_selector == "both" {
            let elf = bittensor_core::pq_guest::migration_program_binary().unwrap();
            let image_id = risc0_binfmt::compute_image_id(&elf).unwrap();
            println!("mini_secret_image_id={image_id}");
            assert_eq!(
                image_id.to_string(),
                bittensor_core::pq_prover::RISC0_MIGRATION_IMAGE_ID_HEX,
                "canonical mini-secret guest changed"
            );
            if kind_selector == "mini-secret-verify" {
                use risc0_zkvm::Receipt;
                let receipt = Receipt::try_from_slice(
                    &fs::read(std::env::var_os("PQ_RECEIPT_PATH").expect("PQ_RECEIPT_PATH"))
                        .unwrap(),
                )
                .unwrap();
                receipt.verify(image_id).unwrap();
                let mut times = Vec::new();
                for _ in 0..11 {
                    let start = Instant::now();
                    receipt.verify(image_id).unwrap();
                    times.push(start.elapsed().as_secs_f64() * 1000.0);
                }
                times.sort_by(f64::total_cmp);
                println!("mini_secret_native_verify_median11_ms={:.3}", times[5]);
            }
            continue;
        }
        let ledger = kind == "ledger";
        let binary = if ledger {
            "pq-ledger-guest-r0"
        } else {
            "pq-evm-guest-r0"
        };
        let elf = bittensor_core::pq_guest::seed_program_binary(
            binary,
            if ledger {
                bittensor_core::pq_guest::RISC0_LEDGER_SEED_IMAGE_ID_HEX
            } else {
                bittensor_core::pq_guest::RISC0_EVM_SEED_IMAGE_ID_HEX
            },
        )
        .unwrap();
        let image_id = risc0_binfmt::compute_image_id(&elf).unwrap();
        println!("{kind}_image_id={image_id}");
        if image_ids_only {
            continue;
        }
        let path = if ledger {
            keys::ledger_path(0, 0).unwrap().to_vec()
        } else {
            keys::default_evm_path(0).unwrap().to_vec()
        };
        let path_bytes: Vec<u8> = path.iter().flat_map(|i| i.to_le_bytes()).collect();
        let pq = if ledger {
            keys::ledger_pq_keypair(&seed, &path).unwrap()
        } else {
            keys::evm_pq_keypair(&seed, &path).unwrap()
        };
        let genesis = [0x42; 32];
        let mut env = ExecutorEnv::builder();
        if ledger {
            let input = PublicInputs {
                address: keys::derive_ledger_address(&seed, &path).unwrap(),
                scheme: 2,
                pq_scheme: 1,
                pq_public_hash: key_commitment_hash(1, pq.public_key()),
                genesis_hash: genesis,
            };
            env.write(&input).unwrap();
        } else {
            let input = EvmPublicInputs {
                address: keys::derive_evm_address(&seed, &path).unwrap(),
                scheme: 0x10,
                pq_scheme: 1,
                pq_public_hash: key_commitment_hash(1, pq.public_key()),
                genesis_hash: genesis,
            };
            env.write(&input).unwrap();
        }
        env.write(&seed.as_slice())
            .unwrap()
            .write(&path_bytes)
            .unwrap()
            .write(&pq.public_key().to_vec())
            .unwrap();
        let env = env.build().unwrap();
        let start = Instant::now();
        let session = ExecutorImpl::from_elf(env, &elf).unwrap().run().unwrap();
        println!(
            "{kind}_execute_seconds={:.6} user_cycles={} paging_cycles={} reserved_cycles={} total_cycles={} segments={}",
            start.elapsed().as_secs_f64(),
            session.user_cycles,
            session.paging_cycles,
            session.reserved_cycles,
            session.total_cycles,
            session.segments.len()
        );
        let journal = session.journal.as_ref().unwrap().bytes.clone();
        println!("{kind}_journal={}", hex::encode(&journal));
        // Wrong seed/path/address must yield no session or receipt.
        let mut wrong_env = ExecutorEnv::builder();
        if ledger {
            let input = PublicInputs {
                address: keys::derive_ledger_address(&seed, &keys::ledger_path(0, 1).unwrap())
                    .unwrap(),
                scheme: 2,
                pq_scheme: 1,
                pq_public_hash: key_commitment_hash(1, pq.public_key()),
                genesis_hash: genesis,
            };
            wrong_env.write(&input).unwrap();
        } else {
            let input = EvmPublicInputs {
                address: keys::derive_evm_address(&seed, &keys::default_evm_path(1).unwrap())
                    .unwrap(),
                scheme: 0x10,
                pq_scheme: 1,
                pq_public_hash: key_commitment_hash(1, pq.public_key()),
                genesis_hash: genesis,
            };
            wrong_env.write(&input).unwrap();
        }
        let wrong_env = wrong_env
            .write(&seed.as_slice())
            .unwrap()
            .write(&path_bytes)
            .unwrap()
            .write(&pq.public_key().to_vec())
            .unwrap()
            .build()
            .unwrap();
        assert!(
            ExecutorImpl::from_elf(wrong_env, &elf)
                .unwrap()
                .run()
                .is_err(),
            "wrong target must panic"
        );
        println!("{kind}_wrong_target_execute_rejected=true");
        let wrong_pq = if ledger {
            keys::ledger_pq_keypair(&seed, &keys::ledger_path(0, 1).unwrap()).unwrap()
        } else {
            keys::evm_pq_keypair(&seed, &keys::default_evm_path(1).unwrap()).unwrap()
        };
        let mut wrong_pq_hash = key_commitment_hash(1, wrong_pq.public_key());
        wrong_pq_hash[0] ^= 1;
        let mut wrong_pq_env = ExecutorEnv::builder();
        if ledger {
            wrong_pq_env
                .write(&PublicInputs {
                    address: keys::derive_ledger_address(&seed, &path).unwrap(),
                    scheme: 2,
                    pq_scheme: 1,
                    pq_public_hash: wrong_pq_hash,
                    genesis_hash: genesis,
                })
                .unwrap();
        } else {
            wrong_pq_env
                .write(&EvmPublicInputs {
                    address: keys::derive_evm_address(&seed, &path).unwrap(),
                    scheme: 0x10,
                    pq_scheme: 1,
                    pq_public_hash: wrong_pq_hash,
                    genesis_hash: genesis,
                })
                .unwrap();
        }
        let wrong_pq_env = wrong_pq_env
            .write(&seed.as_slice())
            .unwrap()
            .write(&path_bytes)
            .unwrap()
            .write(&wrong_pq.public_key().to_vec())
            .unwrap()
            .build()
            .unwrap();
        assert!(
            ExecutorImpl::from_elf(wrong_pq_env, &elf)
                .unwrap()
                .run()
                .is_err(),
            "uncommitted PQ public key hash must panic"
        );
        println!("{kind}_wrong_pq_execute_rejected=true");
        if execute_only {
            continue;
        }
        let prover = get_prover_server(&ProverOpts::composite()).unwrap();
        let start = Instant::now();
        let info = prover
            .prove_session(&VerifierContext::default(), &session)
            .unwrap();
        let core = start.elapsed().as_secs_f64();
        let start = Instant::now();
        let receipt = prover
            .compress(&ProverOpts::succinct(), &info.receipt)
            .unwrap();
        let succinct = start.elapsed().as_secs_f64();
        let bytes = borsh::to_vec(&receipt).unwrap();
        let mut native_times = Vec::new();
        for _ in 0..11 {
            let start = Instant::now();
            receipt.verify(image_id).unwrap();
            native_times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        native_times.sort_by(f64::total_cmp);
        println!(
            "{kind}_composite_prove_seconds={core:.6} succinct_prove_seconds={succinct:.6} total_prove_seconds={} succinct_borsh_bytes={} native_verify_median11_ms={:.3}",
            core + succinct,
            bytes.len(),
            native_times[5]
        );
        if write_fixtures {
            fs::write(
                out.join(format!("r0-{kind}-commitment-succinct.borsh")),
                &bytes,
            )
            .unwrap();
            fs::write(
                out.join(format!("r0-{kind}-pq-public.bin")),
                pq.public_key(),
            )
            .unwrap();
            fs::write(
                out.join(format!("r0-{kind}-commitment-journal.bin")),
                &journal,
            )
            .unwrap();
        }
    }
}
