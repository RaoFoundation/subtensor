use sp_core::sr25519;
// use sp_consensus_aura::sr25519::AuthorityId as AuraId;
// use sp_consensus_grandpa::AuthorityId as GrandpaId;

use node_subtensor::chain_spec::*;

#[test]
fn test_get_from_seed() {
    let seed = "WoOt";
    let pare = get_from_seed::<sr25519::Public>(seed);
    let expected = "5Gj3QEiZaFJPFK1yN4Lkj6FLM4V7GEBCewVBVniuvZ75S2Fd";
    assert_eq!(pare.to_string(), expected);
}

#[test]
#[should_panic(expected = "static values are valid; qed: InvalidFormat")]
fn test_get_from_seed_panics() {
    let bad_seed = "";
    get_from_seed::<sr25519::Public>(bad_seed);
}

#[test]
fn test_get_account_id_from_seed() {
    let seed = "WoOt";
    let account_id = get_account_id_from_seed::<sr25519::Public>(seed);
    let expected = "5Gj3QEiZaFJPFK1yN4Lkj6FLM4V7GEBCewVBVniuvZ75S2Fd";
    assert_eq!(account_id.to_string(), expected);
}

#[test]
#[should_panic(expected = "static values are valid; qed: InvalidFormat")]
fn test_get_account_id_from_seed_panics() {
    let bad_seed = "";
    get_account_id_from_seed::<sr25519::Public>(bad_seed);
}

#[test]
fn test_authority_keys_from_seed() {
    let seed = "WoOt";
    let (aura_id, grandpa_id) = authority_keys_from_seed(seed);

    let expected_aura_id = "5Gj3QEiZaFJPFK1yN4Lkj6FLM4V7GEBCewVBVniuvZ75S2Fd";
    let expected_grandpa_id = "5H7623Nvxq655p9xrLQPip1mwssFRMfL5fvT5LUSa4nWwLSm";

    assert_eq!(aura_id.to_string(), expected_aura_id);
    assert_eq!(grandpa_id.to_string(), expected_grandpa_id);
}

#[test]
#[should_panic(expected = "static values are valid; qed: InvalidFormat")]
fn test_authority_keys_from_seed_panics() {
    let bad_seed = "";
    authority_keys_from_seed(bad_seed);
}

#[test]
fn named_pq_presets_install_signable_authorities_for_the_advertised_scheme()
-> Result<(), Box<dyn std::error::Error>> {
    use node_subtensor::pq_keystore::PqKeystore;
    use std::{process::Command, sync::Arc};
    use subtensor_pq_consensus::ConsensusSchemeId::{MlDsa44, SlhDsaShake128s};

    // Non-raw build-spec embeds the Wasm without executing it. An empty module
    // lets native CI exercise the real CLI even with SKIP_WASM_BUILD.
    let base = tempfile::tempdir()?;
    let wasm = base.path().join("runtime.wasm");
    std::fs::write(&wasm, b"\0asm\x01\0\0\0")?;
    let store = PqKeystore::new(Arc::new(sc_keystore::LocalKeystore::in_memory()));
    for (preset, scheme, label, count) in [
        ("slh-dev", SlhDsaShake128s, "slh-dsa-shake-128s", 1),
        ("slh-local", SlhDsaShake128s, "slh-dsa-shake-128s", 4),
        ("ml-local", MlDsa44, "ml-dsa-44", 1),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_node-subtensor"))
            .args([
                "build-spec",
                "--chain",
                preset,
                "--disable-default-bootnode",
            ])
            .arg("--base-path")
            .arg(base.path())
            .env(localnet::LOCALNET_RUNTIME_WASM_ENV, &wasm)
            .output()?;
        assert!(
            output.status.success(),
            "{preset}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let aura: Vec<AuraId> = serde_json::from_value(
            json.pointer("/genesis/runtimeGenesis/patch/aura/authorities")
                .ok_or("missing Aura roster")?
                .clone(),
        )?;
        let grandpa: sp_consensus_grandpa::AuthorityList = serde_json::from_value(
            json.pointer("/genesis/runtimeGenesis/patch/grandpa/authorities")
                .ok_or("missing GRANDPA roster")?
                .clone(),
        )?;
        assert_eq!(aura.len(), count);
        assert_eq!(grandpa.len(), count);
        for ((author, (voter, weight)), name) in aura
            .iter()
            .zip(grandpa.iter())
            .zip(["One", "Two", "Three", "Four"])
        {
            assert_eq!(*weight, 1);
            assert_ne!(author, voter);
            for (id, key_type, role) in [
                (author, sp_application_crypto::key_types::AURA, "aura"),
                (voter, sp_application_crypto::key_types::GRANDPA, "grandpa"),
            ] {
                assert_eq!(id.scheme(), Some(scheme));
                let suri = format!("//{name}//{label}//{role}");
                assert_eq!(&store.generate_ml(key_type, scheme, Some(&suri))?, id);
                if name == "One" {
                    let account = [1u8; 32];
                    let proof = store
                        .ml_proof_of_possession(key_type, id, &account)?
                        .ok_or("missing signing key")?;
                    let msg = subtensor_pq_consensus::pop_message(&account, id.raw_public_bytes());
                    assert!(scheme.verify(
                        id.raw_public_bytes(),
                        &msg,
                        subtensor_pq_consensus::POP_ACCOUNT_CONTEXT,
                        &proof
                    ));
                }
            }
        }
    }
    Ok(())
}

// Fresh local validators must acquire both consensus roles through normal node startup.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[test]
fn named_validators_start_with_signable_preset_keys() -> Result<(), Box<dyn std::error::Error>> {
    use node_subtensor::pq_keystore::PqKeystore;
    use sp_application_crypto::key_types::{AURA, GRANDPA};
    use sp_core::Pair;
    use sp_keystore::Keystore;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use subtensor_pq_consensus::{AURA_CONTEXT, ConsensusSchemeId, GRANDPA_CONTEXT, PQ_CRYPTO_ID};

    // A running service executes genesis. Use the embedded runtime or the same
    // externally supplied Wasm as the localnet and release E2E jobs.
    if node_subtensor_runtime::WASM_BINARY.is_none()
        && std::env::var_os(localnet::LOCALNET_RUNTIME_WASM_ENV).is_none()
    {
        return Ok(());
    }
    struct RunningNode(Child);
    impl Drop for RunningNode {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    for (chain, flags, member, scheme) in [
        (
            "slh-dev",
            &["--one"][..],
            "One",
            ConsensusSchemeId::SlhDsaShake128s,
        ),
        (
            "slh-local",
            &["--validator", "--name", "Four"][..],
            "Four",
            ConsensusSchemeId::SlhDsaShake128s,
        ),
        (
            "ml-local",
            &["--one"][..],
            "One",
            ConsensusSchemeId::MlDsa44,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let keys_dir = dir.path().join("keystore");
        let store = PqKeystore::new(Arc::new(sc_keystore::LocalKeystore::open(&keys_dir, None)?));
        let (author, voter) = pq_authority_keys_from_seed(member, scheme);
        let keys = [(author.to_raw_vec(), AURA), (voter.to_raw_vec(), GRANDPA)];
        assert!(!store.has_keys(&keys));
        let log = dir.path().join("node.log");
        let mut process = RunningNode(
            Command::new(env!("CARGO_BIN_EXE_node-subtensor"))
                .args([
                    "--chain",
                    chain,
                    "--initial-consensus",
                    "aura",
                    "--rpc-port",
                    "0",
                    "--listen-addr",
                    "/ip4/127.0.0.1/tcp/0",
                    "--no-prometheus",
                    "--no-telemetry",
                    "--no-mdns",
                ])
                // The service requires a P2P identity for validators; consensus keys start empty.
                .arg("--node-key")
                .arg(hex::encode(sp_core::ed25519::Pair::generate().1))
                .args(flags)
                .arg("--base-path")
                .arg(dir.path())
                .arg("--keystore-path")
                .arg(&keys_dir)
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&log)?)
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(90);
        while !store.has_keys(&keys) {
            if process.0.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(format!(
                    "{chain} failed to provision {member}: {}",
                    std::fs::read_to_string(&log)?
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        for (id, role, context) in [
            (author, AURA, AURA_CONTEXT),
            (voter, GRANDPA, GRANDPA_CONTEXT),
        ] {
            let signature = store
                .sign_with(role, PQ_CRYPTO_ID, &id.to_raw_vec(), b"startup")?
                .ok_or("validator has no signing key")?;
            assert!(scheme.verify(id.as_ref(), b"startup", context, &signature));
        }
    }
    Ok(())
}
