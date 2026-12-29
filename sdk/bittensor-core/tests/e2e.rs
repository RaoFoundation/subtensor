#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod e2e_support;

use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

use bittensor_core::client::{
    as_str, as_u128, field, value_bytes, SubnetHyperparameter, SubnetHyperparameterValue,
};
use bittensor_core::codec::Value;
use bittensor_core::keys::Keypair;
#[cfg(feature = "pq-prover")]
use bittensor_core::keys::{CRYPTO_HASHED, CRYPTO_MLDSA65_FIXED, CRYPTO_SR25519};
use bittensor_core::transaction::{Executor, IntentCall, Policy, SignerRole, Spend, Wallet};
use bittensor_core::CoreError;
#[cfg(feature = "pq-prover")]
use codec::Encode;
use e2e_support::*;

fn value_list(value: &Value) -> &[Value] {
    match value {
        Value::List(values) => values,
        other => panic!("expected list, got {other:#?}"),
    }
}

fn tuple(value: &Value) -> &[Value] {
    match value {
        Value::Tuple(values) => values,
        other => panic!("expected tuple, got {other:#?}"),
    }
}

fn value_contains_str(value: &Value, expected: &str) -> bool {
    match value {
        Value::Str(value) => value == expected,
        Value::Bytes(bytes) => std::str::from_utf8(bytes).is_ok_and(|value| value == expected),
        Value::List(values) | Value::Tuple(values) => values
            .iter()
            .any(|value| value_contains_str(value, expected)),
        Value::Dict(entries) => entries.iter().any(|(key, value)| {
            value_contains_str(key, expected) || value_contains_str(value, expected)
        }),
        _ => false,
    }
}

fn text_bytes(value: &Value) -> Option<String> {
    value_bytes(value).and_then(|bytes| String::from_utf8(bytes).ok())
}

fn value_contains_u128(value: &Value, expected: u128) -> bool {
    match value {
        Value::Uint(value) => *value == expected,
        Value::Int(value) => u128::try_from(*value).ok() == Some(expected),
        Value::List(values) | Value::Tuple(values) => values
            .iter()
            .any(|value| value_contains_u128(value, expected)),
        Value::Dict(entries) => entries.iter().any(|(key, value)| {
            value_contains_u128(key, expected) || value_contains_u128(value, expected)
        }),
        _ => false,
    }
}

fn hyperparameter<'a>(
    params: &'a Option<Vec<SubnetHyperparameter>>,
    name: &str,
) -> Option<&'a SubnetHyperparameterValue> {
    params
        .as_ref()?
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| &entry.value)
}

fn revealed_commitment_contains(value: &Value, expected: &[u8]) -> bool {
    let Value::List(reveals) = value else {
        return false;
    };
    reveals.iter().any(|reveal| {
        let Value::Tuple(fields) = reveal else {
            return false;
        };
        matches!(fields.as_slice(), [data, block]
            if value_bytes(data).as_deref() == Some(expected)
                && as_u128(block).is_some_and(|block| block > 0))
    })
}

macro_rules! intent_plan_test {
    ($name:ident, $op:literal) => {
        #[test]
        fn $name() {
            let ctx = TestContext::new();
            let netuid = ctx.reusable_owned_subnet();
            let intent = sample_intent(&ctx, $op, netuid).expect("Rust SDK intent sample");
            let plan = ctx
                .executor()
                .plan(&intent, &ctx.alice)
                .unwrap_or_else(|error| panic!("{} failed to plan: {error}", $op));
            assert_eq!(plan.op, $op);
            assert!(!plan.call_data.is_empty());
        }
    };
}

intent_plan_test!(intent_add_proxy, "add_proxy");
intent_plan_test!(intent_add_stake, "add_stake");
intent_plan_test!(intent_add_stake_limit, "add_stake_limit");
intent_plan_test!(intent_associate_evm_key, "associate_evm_key");
intent_plan_test!(intent_associate_hotkey, "associate_hotkey");
intent_plan_test!(intent_batch, "batch");
intent_plan_test!(intent_burned_register, "burned_register");
intent_plan_test!(intent_claim_root, "claim_root");
intent_plan_test!(intent_claim_root_with_hotkey, "claim_root_with_hotkey");
intent_plan_test!(
    intent_clear_coldkey_swap_announcement,
    "clear_coldkey_swap_announcement"
);
intent_plan_test!(intent_commit_weights, "commit_weights");
intent_plan_test!(intent_contribute_crowdloan, "contribute_crowdloan");
intent_plan_test!(intent_create_crowdloan, "create_crowdloan");
intent_plan_test!(intent_create_pure_proxy, "create_pure_proxy");
intent_plan_test!(intent_decrease_take, "decrease_take");
intent_plan_test!(intent_dispute_coldkey_swap, "dispute_coldkey_swap");
intent_plan_test!(intent_dissolve_crowdloan, "dissolve_crowdloan");
intent_plan_test!(intent_evm_withdraw, "evm_withdraw");
intent_plan_test!(intent_execute_proxy_announced, "execute_proxy_announced");
intent_plan_test!(intent_finalize_crowdloan, "finalize_crowdloan");
intent_plan_test!(intent_fund_evm_key, "fund_evm_key");
intent_plan_test!(intent_increase_take, "increase_take");
intent_plan_test!(intent_kill_pure_proxy, "kill_pure_proxy");
intent_plan_test!(intent_lock_stake, "lock_stake");
intent_plan_test!(intent_move_lock, "move_lock");
intent_plan_test!(intent_move_stake, "move_stake");
intent_plan_test!(intent_multisig_approve, "multisig_approve");
intent_plan_test!(intent_multisig_cancel, "multisig_cancel");
intent_plan_test!(intent_multisig_execute, "multisig_execute");
intent_plan_test!(intent_multisig_threshold_1, "multisig_threshold_1");
intent_plan_test!(intent_refund_crowdloan, "refund_crowdloan");
intent_plan_test!(intent_register_leased_network, "register_leased_network");
intent_plan_test!(intent_register_subnet, "register_subnet");
intent_plan_test!(intent_remove_proxies, "remove_proxies");
intent_plan_test!(intent_remove_proxy, "remove_proxy");
intent_plan_test!(intent_remove_stake, "remove_stake");
intent_plan_test!(intent_remove_stake_limit, "remove_stake_limit");
intent_plan_test!(intent_reset_axon, "reset_axon");
intent_plan_test!(intent_reveal_weights, "reveal_weights");
intent_plan_test!(intent_root_register, "root_register");
intent_plan_test!(intent_serve_axon, "serve_axon");
intent_plan_test!(intent_serve_axon_tls, "serve_axon_tls");
intent_plan_test!(intent_serve_prometheus, "serve_prometheus");
intent_plan_test!(intent_set_auto_stake, "set_auto_stake");
intent_plan_test!(intent_set_childkey_take, "set_childkey_take");
intent_plan_test!(intent_set_children, "set_children");
intent_plan_test!(
    intent_set_crowdloan_max_contribution,
    "set_crowdloan_max_contribution"
);
intent_plan_test!(intent_set_hyperparameter, "set_hyperparameter");
intent_plan_test!(intent_set_identity, "set_identity");
intent_plan_test!(intent_set_mechanism_count, "set_mechanism_count");
intent_plan_test!(intent_set_perpetual_lock, "set_perpetual_lock");
intent_plan_test!(intent_set_subnet_identity, "set_subnet_identity");

intent_plan_test!(intent_set_take, "set_take");
intent_plan_test!(intent_set_weights, "set_weights");
intent_plan_test!(intent_stake_burn, "stake_burn");
intent_plan_test!(intent_start_call, "start_call");
intent_plan_test!(intent_swap_coldkey, "swap_coldkey");
intent_plan_test!(intent_swap_coldkey_announced, "swap_coldkey_announced");
intent_plan_test!(intent_swap_hotkey, "swap_hotkey");
intent_plan_test!(intent_swap_stake, "swap_stake");
intent_plan_test!(intent_terminate_lease, "terminate_lease");
intent_plan_test!(intent_transfer, "transfer");
intent_plan_test!(intent_transfer_all, "transfer_all");
intent_plan_test!(intent_transfer_stake, "transfer_stake");
intent_plan_test!(intent_trim_subnet, "trim_subnet");
intent_plan_test!(intent_unstake_all, "unstake_all");
intent_plan_test!(intent_unstake_all_alpha, "unstake_all_alpha");
intent_plan_test!(intent_update_crowdloan_cap, "update_crowdloan_cap");
intent_plan_test!(intent_update_crowdloan_end, "update_crowdloan_end");
intent_plan_test!(
    intent_update_crowdloan_min_contribution,
    "update_crowdloan_min_contribution"
);
intent_plan_test!(intent_update_symbol, "update_symbol");
intent_plan_test!(intent_withdraw_crowdloan, "withdraw_crowdloan");

#[test]
fn test_batch_applies_all_children_atomically() {
    let ctx = TestContext::new();
    let dave = Wallet::from_uris("//Dave", "//Dave//hot")
        .expect("Dave wallet")
        .coldkey
        .ss58_address();
    let eve = Wallet::from_uris("//Eve", "//Eve//hot")
        .expect("Eve wallet")
        .coldkey
        .ss58_address();
    let dave_before = ctx.client.balance_rao(&dave).expect("Dave balance");
    let eve_before = ctx.client.balance_rao(&eve).expect("Eve balance");
    let batch = IntentCall::batch(
        &ctx.client,
        vec![
            transfer(dave.clone(), amount_tao(1)),
            transfer(eve.clone(), amount_tao(2)),
        ],
    )
    .expect("batch composes");
    let result = ctx
        .executor()
        .execute(&batch, &ctx.alice)
        .expect("batch submits");
    assert_success(&result);
    assert_eq!(
        ctx.client.balance_rao(&dave).expect("Dave balance") - dave_before,
        amount_tao(1)
    );
    assert_eq!(
        ctx.client.balance_rao(&eve).expect("Eve balance") - eve_before,
        amount_tao(2)
    );
}

#[test]
fn test_failed_batch_reverts_everything() {
    let ctx = TestContext::new();
    let dave = Wallet::from_uris("//Dave", "//Dave//hot")
        .expect("Dave wallet")
        .coldkey
        .ss58_address();
    let eve = Wallet::from_uris("//Eve", "//Eve//hot")
        .expect("Eve wallet")
        .coldkey
        .ss58_address();
    let dave_before = ctx.client.balance_rao(&dave).expect("Dave balance");
    let batch = IntentCall::batch(
        &ctx.client,
        vec![
            transfer(dave.clone(), amount_tao(1)),
            transfer(eve, amount_tao(10_000_000_000)),
        ],
    )
    .expect("batch composes");
    let result = ctx
        .executor()
        .execute(&batch, &ctx.alice)
        .expect("batch submits");
    assert!(!result.success);
    assert_eq!(
        ctx.client.balance_rao(&dave).expect("Dave balance"),
        dave_before
    );
}

#[test]
fn test_policy_aggregates_spend_across_batch() {
    let ctx = TestContext::new();
    let dave = Wallet::from_uris("//Dave", "//Dave//hot")
        .expect("Dave wallet")
        .coldkey
        .ss58_address();
    let eve = Wallet::from_uris("//Eve", "//Eve//hot")
        .expect("Eve wallet")
        .coldkey
        .ss58_address();
    let batch = IntentCall::batch(
        &ctx.client,
        vec![transfer(dave, 600_000_000), transfer(eve, 600_000_000)],
    )
    .expect("batch composes");
    let policy = Policy {
        max_spend_rao: Some(amount_tao(1)),
        ..Policy::default()
    };
    let plan = ctx
        .executor()
        .plan_with_policy(&batch, &ctx.alice, &policy)
        .expect("batch plans");
    assert!(!plan.ok());
}

#[test]
fn test_mev_shield_next_key_is_mlkem768() {
    let ctx = TestContext::new();
    // NextKey is None until every localnet authority has authored a block and
    // announced its key (the rotation inherent kills NextKey whenever the
    // next-next author has no AuthorKeys entry yet), so poll instead of
    // reading once right after startup.
    let deadline = Instant::now() + Duration::from_secs(30);
    let key = loop {
        let key = ctx
            .client
            .query("MevShield", "NextKey", &[], None)
            .expect("NextKey read");
        if let Some(bytes) = value_bytes(&key) {
            break bytes;
        }
        assert!(
            Instant::now() < deadline,
            "NextKey not announced within 30s"
        );
        thread::sleep(Duration::from_millis(250));
    };
    assert_eq!(key.len(), 1_184);
}

#[test]
fn test_submit_shielded_runs_full_pipeline() {
    let ctx = TestContext::new();
    let bob_cold = ctx.bob.coldkey.ss58_address();
    let bob_before = ctx.client.balance_rao(&bob_cold).expect("bob balance");
    let amount = amount_tao(2);
    let intent = transfer(bob_cold.clone(), amount);

    // Localnet runs 250 ms slots, so an attempt that lands right across a slot
    // rotation can still see a rotated key before reaching the proposer. Retry
    // only while Bob's balance is unchanged, then require full carrier + inner
    // execution.
    let mut last_result = None;
    for attempt in 0..5 {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let key = ctx
                .client
                .query("MevShield", "NextKey", &[], None)
                .expect("NextKey read");
            if value_bytes(&key).is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "NextKey not announced within 30s before shielded submit (attempt {attempt})"
            );
            thread::sleep(Duration::from_millis(100));
        }

        let result = ctx
            .executor()
            .submit_shielded(&intent, &ctx.alice, None)
            .expect("shielded pipeline returns a typed outcome");
        if result.success {
            assert_eq!(result.data.get("shielded"), Some(&Value::Bool(true)));
            let bob_after = ctx.client.balance_rao(&bob_cold).expect("bob balance");
            assert_eq!(
                bob_after,
                bob_before + amount,
                "shielded transfer succeeded without crediting Bob"
            );
            return;
        }
        let bob_now = ctx.client.balance_rao(&bob_cold).expect("bob balance");
        assert_eq!(
            bob_now, bob_before,
            "shielded transfer failed after crediting Bob: {result:#?}"
        );
        // The carrier either failed pool validation or landed without
        // executing the inner call; reconcile Alice's reservation floor before
        // retrying so an unused inner nonce does not create a future-pool gap.
        wait_for_blocks(&ctx.client, 2);
        let bob_reconciled = ctx.client.balance_rao(&bob_cold).expect("bob balance");
        assert_eq!(
            bob_reconciled, bob_before,
            "shielded transfer landed asynchronously after failure outcome: {result:#?}"
        );
        ctx.client
            .invalidate_nonce(&ctx.alice.coldkey.ss58_address())
            .expect("invalidate nonce after reconciled shielded retry");
        last_result = Some(result);
    }

    let result = last_result.expect("at least one shielded submission attempt");
    assert_success(&result);
}

#[test]
fn test_crowdloan_create_read_update() {
    let ctx = TestContext::new();
    let current = ctx.client.block_number().expect("block number");
    let create = IntentCall::new(
        "create_crowdloan",
        SignerRole::Coldkey,
        "Crowdloan",
        "create",
        record([
            ("deposit", u128v(amount_tao(100))),
            ("min_contribution", u128v(amount_tao(1))),
            ("cap", u128v(amount_tao(1_000))),
            ("end", u64v(current.saturating_add(5_000))),
            ("call", Value::Null),
            ("target_address", s(ctx.bob.coldkey.ss58_address())),
        ]),
    )
    .spend(Spend::Bounded(amount_tao(100)));
    let result = ctx
        .executor()
        .execute(&create, &ctx.alice)
        .expect("create submits");
    assert_success(&result);

    let next = ctx
        .client
        .query("Crowdloan", "NextCrowdloanId", &[], None)
        .expect("next id");
    let id = u32::try_from(as_u128(&next).expect("integer next id") - 1).expect("u32 id");
    let info = ctx
        .client
        .query("Crowdloan", "Crowdloans", &[u32v(id)], None)
        .expect("crowdloan read");
    let alice_cold = ctx.alice.coldkey.ss58_address();
    assert_eq!(
        field(&info, "creator").and_then(as_str),
        Some(alice_cold.as_str())
    );
    assert!(field(&info, "raised").and_then(as_u128).unwrap_or_default() >= amount_tao(100));
    assert_eq!(
        field(&info, "cap").and_then(as_u128),
        Some(amount_tao(1_000))
    );

    let update = IntentCall::new(
        "update_crowdloan_cap",
        SignerRole::Coldkey,
        "Crowdloan",
        "update_cap",
        record([
            ("crowdloan_id", u32v(id)),
            ("new_cap", u128v(amount_tao(2_000))),
        ]),
    );
    let result = ctx
        .executor()
        .execute(&update, &ctx.alice)
        .expect("update submits");
    assert_success(&result);
    let info = ctx
        .client
        .query("Crowdloan", "Crowdloans", &[u32v(id)], None)
        .expect("crowdloan read");
    assert_eq!(
        field(&info, "cap").and_then(as_u128),
        Some(amount_tao(2_000))
    );
}

#[test]
fn test_nonexistent_subnet_maps_to_semantic_code() {
    let ctx = TestContext::new();
    let intent = IntentCall::new(
        "burned_register",
        SignerRole::Coldkey,
        "SubtensorModule",
        "burned_register",
        record([
            ("netuid", u16v(999)),
            ("hotkey", s(ctx.alice.hotkey.ss58_address())),
        ]),
    );
    let result = ctx
        .executor()
        .execute(&intent, &ctx.alice)
        .expect("call submits");
    assert!(!result.success);
    assert_eq!(
        result
            .error
            .as_ref()
            .map(|error| error.semantic_code.as_str()),
        Some("subnet_not_exists")
    );
}

#[test]
fn test_compose_nested_sudo_call() {
    let ctx = TestContext::new();
    let before = ctx
        .client
        .query("SubtensorModule", "TxRateLimit", &[], None)
        .expect("TxRateLimit read");
    let before = as_u128(&before).expect("TxRateLimit integer");
    let inner = ctx
        .client
        .compose_call(
            "AdminUtils",
            "sudo_set_tx_rate_limit",
            &record([("tx_rate_limit", u128v(before.saturating_add(1)))]),
        )
        .expect("admin call composes");
    let outer = IntentCall::new(
        "raw_sudo",
        SignerRole::Coldkey,
        "Sudo",
        "sudo",
        record([("call", bytes(inner))]),
    )
    .raw();
    let result = ctx
        .executor()
        .execute(&outer, &ctx.alice)
        .expect("sudo submits");
    assert_success(&result);
    let after = ctx
        .client
        .query("SubtensorModule", "TxRateLimit", &[], None)
        .expect("TxRateLimit read");
    assert_eq!(as_u128(&after), Some(before.saturating_add(1)));
}

#[cfg(feature = "pq-prover")]
struct DefaultRotatingMigrationSetup {
    account: Keypair,
    rotating: Keypair,
    commitment: [u8; 32],
    proof: thread::JoinHandle<Result<Vec<u8>, CoreError>>,
}

#[cfg(feature = "pq-prover")]
fn start_default_rotating_migration_proof(genesis_hash: [u8; 32]) -> DefaultRotatingMigrationSetup {
    const MNEMONIC: &str = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
    let account = Keypair::from_mnemonic(MNEMONIC, CRYPTO_SR25519, None).expect("mnemonic account");
    let address = account.public_key_bytes();
    let mini = bittensor_core::keys::mini_secret_from_mnemonic(MNEMONIC, None).unwrap();
    let base = bittensor_core::keys::derive_hashed_v1_migration_seed(&mini);
    let algorithm = bittensor_core::keys::hashed_v1_alg_byte(CRYPTO_HASHED).unwrap();
    let master = bittensor_core::keys::scope_hashed_v1_migration_seed(
        &base,
        &address,
        &genesis_hash,
        algorithm,
    )
    .expect("derive scoped migration master");
    let rotating = Keypair::from_migrated_seed(&master, address, CRYPTO_HASHED, 42).unwrap();
    let commitment = rotating.hashed_commitment(0).unwrap();
    let proof = thread::spawn(move || {
        bittensor_core::pq_prover::migrate_proof(&mini, algorithm, &commitment, genesis_hash)
    });
    DefaultRotatingMigrationSetup {
        account,
        rotating,
        commitment,
        proof,
    }
}

// PROTECTED_REGRESSION: payments and signing retain the original funded AccountId after the default migration; changes require explicit human approval.
#[cfg(feature = "pq-prover")]
fn default_rotating_migration_preserves_received_funds_and_authorizes_during_freeze(
    ctx: &TestContext,
    setup: DefaultRotatingMigrationSetup,
) {
    let DefaultRotatingMigrationSetup {
        account,
        rotating,
        commitment,
        proof,
    } = setup;
    let runtime = ctx.client.runtime().expect("local runtime metadata");
    let fund = runtime
        .compose_call(
            "Balances",
            "transfer_keep_alive",
            &record([
                ("dest", s(account.ss58_address())),
                ("value", u128v(amount_tao(10))),
            ]),
        )
        .expect("compose funding transfer");
    let funded = ctx
        .client
        .submit(&fund, &ctx.alice.coldkey, None, None, true)
        .expect("fund migration account");
    assert_success(&funded);

    // Use a funded PQ Sudo so freeze preserves a usable governance path.
    let root = Keypair::from_seed(&[42; 32], CRYPTO_MLDSA65_FIXED).unwrap();
    let submit = |module, name, args: Value, signer: &Keypair, sudo: bool| {
        let inner = runtime.compose_call(module, name, &args).unwrap();
        let call = if sudo {
            runtime
                .compose_call("Sudo", "sudo", &record([("call", bytes(inner))]))
                .unwrap()
        } else {
            inner
        };
        assert_success(&ctx.client.submit(&call, signer, None, None, true).unwrap());
    };
    submit(
        "AdminUtils",
        "sudo_set_hashed_accounts_enabled",
        record([("enabled", Value::Bool(true))]),
        &ctx.alice.coldkey,
        true,
    );
    submit(
        "Balances",
        "transfer_keep_alive",
        record([
            ("dest", s(root.ss58_address())),
            ("value", u128v(amount_tao(3))),
        ]),
        &ctx.alice.coldkey,
        false,
    );
    submit(
        "Sudo",
        "set_key",
        record([("new", s(root.ss58_address()))]),
        &ctx.alice.coldkey,
        false,
    );
    submit(
        "PqKeys",
        "set_ec_frozen",
        record([("frozen", Value::Bool(true))]),
        &root,
        true,
    );
    assert_eq!(
        ctx.client.query("PqKeys", "EcFrozen", &[], None).unwrap(),
        Value::Bool(true)
    );
    let proof = proof
        .join()
        .expect("local mnemonic migration proof thread")
        .expect("local mnemonic migration proof");
    let migrate = runtime
        .compose_call(
            "PqKeys",
            "migrate_with_proof",
            &record([
                ("address", s(account.ss58_address())),
                (
                    "descriptor",
                    record([
                        ("version", u128v(1)),
                        ("scheme", s("Sr25519")),
                        ("initial_commitment", bytes(commitment.to_vec())),
                    ]),
                ),
                ("proof", bytes(proof)),
            ]),
        )
        .expect("compose mnemonic migration");
    let mut unsigned = vec![4u8];
    unsigned.extend_from_slice(&migrate);
    let mut encoded = Vec::new();
    codec::Compact(u32::try_from(unsigned.len()).expect("extrinsic length"))
        .encode_to(&mut encoded);
    encoded.extend_from_slice(&unsigned);
    let unsigned = encoded;
    let hash = format!("0x{}", hex::encode(sp_core::hashing::blake2_256(&unsigned)));
    let result = ctx
        .client
        .submit_encoded(&unsigned, hash, true)
        .expect("submit mnemonic migration");
    assert_success(&result);

    let transfer = runtime
        .compose_call(
            "Balances",
            "transfer_keep_alive",
            &record([
                ("dest", s(ctx.bob.coldkey.ss58_address())),
                ("value", u128v(amount_tao(1))),
            ]),
        )
        .expect("compose transfer");
    let nonce = ctx
        .client
        .account_next_index(&account.ss58_address())
        .expect("migration account nonce");
    let rejected = ctx
        .client
        .submit(&transfer, &account, Some(nonce), None, true)
        .expect("classical authorization rejection");
    assert!(
        !rejected.success,
        "migrated account accepted EC authorization"
    );
    assert_eq!(
        ctx.client
            .account_next_index(&account.ss58_address())
            .expect("unchanged nonce"),
        nonce
    );
    let descriptor_account =
        Keypair::from_hashed_descriptor(&rotating.authorization_descriptor().unwrap(), 42)
            .unwrap()
            .ss58_address();
    let previous = ctx.client.balance_rao(&account.ss58_address()).unwrap();
    let wrong_balance = ctx.client.balance_rao(&descriptor_account).unwrap();
    submit(
        "Balances",
        "transfer_keep_alive",
        record([
            ("dest", s(rotating.hashed_receiving_address().unwrap())),
            ("value", u128v(amount_tao(1))),
        ]),
        &root,
        false,
    );
    assert_eq!(
        ctx.client.balance_rao(&account.ss58_address()).unwrap(),
        previous + amount_tao(1)
    );
    assert_eq!(
        ctx.client.balance_rao(&descriptor_account).unwrap(),
        wrong_balance
    );
    let bob_before = ctx
        .client
        .balance_rao(&ctx.bob.coldkey.ss58_address())
        .unwrap();
    assert_success(
        &ctx.client
            .submit(&transfer, &rotating, None, None, true)
            .unwrap(),
    );
    assert_eq!(
        ctx.client
            .balance_rao(&ctx.bob.coldkey.ss58_address())
            .unwrap(),
        bob_before + amount_tao(1)
    );
}

#[test]
fn test_regular_commitment_stays_readable() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let hotkey = ctx.alice.hotkey.ss58_address();
    let info = record([(
        "fields",
        list([list([Value::Dict(vec![(
            s("Raw5"),
            bytes(b"hello".to_vec()),
        )])])]),
    )]);
    let raw = IntentCall::new(
        "raw_commitment",
        SignerRole::Hotkey,
        "Commitments",
        "set_commitment",
        record([("netuid", u(netuid)), ("info", info)]),
    )
    .touches([netuid])
    .raw();
    let policy = Policy {
        max_spend_rao: Some(amount_tao(100)),
        ..Policy::default()
    };
    let plan = ctx
        .executor()
        .plan_with_policy(&raw, &ctx.alice, &policy)
        .expect("raw call plans");
    assert!(!plan.ok());

    let result = ctx
        .executor()
        .execute(&raw, &ctx.alice)
        .expect("commitment submits");
    assert_success(&result);
    let commitment = ctx
        .client
        .query(
            "Commitments",
            "CommitmentOf",
            &[u(netuid), s(hotkey.clone())],
            None,
        )
        .expect("commitment read");
    assert!(!matches!(commitment, Value::Null));
    let fields = field(&commitment, "info")
        .and_then(|info| field(info, "fields"))
        .expect("commitment fields");
    let raw = value_list(fields).first().expect("one commitment field");
    assert_eq!(
        field(raw, "Raw5").and_then(value_bytes).as_deref(),
        Some(b"hello".as_slice())
    );
    let revealed = ctx
        .client
        .query(
            "Commitments",
            "RevealedCommitments",
            &[u(netuid), s(hotkey)],
            None,
        )
        .expect("revealed commitment read");
    assert!(matches!(revealed, Value::Null));
}

#[test]
fn test_timelocked_commitment_reveals_plaintext() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let hotkey = ctx.alice.hotkey.ss58_address();
    let plaintext = b"rust-sdk-timelock-e2e";

    // Wait for the localnet's drand bridge to establish its current round,
    // then leave enough time to encrypt and submit before the target pulse.
    let drand_deadline = Instant::now() + Duration::from_secs(30);
    let last_stored_round = loop {
        let value = ctx
            .client
            .query("Drand", "LastStoredRound", &[], None)
            .expect("last drand round read");
        if let Some(round) = as_u128(&value).and_then(|round| u64::try_from(round).ok()) {
            if round > 0 {
                break round;
            }
        }
        assert!(
            Instant::now() < drand_deadline,
            "timed out waiting for the drand bridge to initialize"
        );
        thread::sleep(Duration::from_millis(100));
    };
    let reveal_round = last_stored_round.saturating_add(2);
    let (encrypted, encrypted_round) =
        bittensor_core::timelock::encrypt_at_round(plaintext, reveal_round)
            .expect("timelock encryption");
    assert_eq!(encrypted_round, reveal_round);

    let timelocked = Value::Dict(vec![(
        s("TimelockEncrypted"),
        record([
            ("encrypted", bytes(encrypted)),
            ("reveal_round", u64v(reveal_round)),
        ]),
    )]);
    let info = record([("fields", list([list([timelocked])]))]);
    let call = IntentCall::new(
        "raw_timelocked_commitment",
        SignerRole::Hotkey,
        "Commitments",
        "set_commitment",
        record([("netuid", u(netuid)), ("info", info)]),
    )
    .touches([netuid])
    .raw();
    let result = ctx
        .executor()
        .execute(&call, &ctx.alice)
        .expect("timelocked commitment submits");
    assert_success(&result);

    let pending = ctx
        .client
        .query(
            "Commitments",
            "CommitmentOf",
            &[u(netuid), s(hotkey.clone())],
            None,
        )
        .expect("pending timelocked commitment read");
    assert!(!matches!(pending, Value::Null));
    assert!(value_contains_str(&pending, "TimelockEncrypted"));
    assert!(value_contains_u128(&pending, u128::from(reveal_round)));
    let before_reveal = ctx
        .client
        .query(
            "Commitments",
            "RevealedCommitments",
            &[u(netuid), s(hotkey.clone())],
            None,
        )
        .expect("revealed commitments read before target round");
    assert!(matches!(before_reveal, Value::Null));

    let reveal_deadline = Instant::now() + Duration::from_secs(45);
    let revealed = loop {
        let value = ctx
            .client
            .query(
                "Commitments",
                "RevealedCommitments",
                &[u(netuid), s(hotkey.clone())],
                None,
            )
            .expect("revealed commitments read");
        if revealed_commitment_contains(&value, plaintext) {
            break value;
        }
        if Instant::now() >= reveal_deadline {
            let current_round = ctx
                .client
                .query("Drand", "LastStoredRound", &[], None)
                .expect("last drand round diagnostic");
            let pending = ctx
                .client
                .query(
                    "Commitments",
                    "CommitmentOf",
                    &[u(netuid), s(hotkey.clone())],
                    None,
                )
                .expect("pending commitment diagnostic");
            panic!(
                "timed out waiting for commitment reveal at drand round {reveal_round}; \
                 LastStoredRound: {current_round:#?}; CommitmentOf: {pending:#?}; \
                 RevealedCommitments: {value:#?}"
            );
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(revealed_commitment_contains(&revealed, plaintext));

    let pending_after_reveal = ctx
        .client
        .query("Commitments", "CommitmentOf", &[u(netuid), s(hotkey)], None)
        .expect("commitment read after reveal");
    assert!(matches!(pending_after_reveal, Value::Null));
}

#[test]
fn test_coldkey_swap() {
    let ctx = TestContext::new();
    let swapper = random_wallet();
    let new_cold = random_wallet().coldkey.ss58_address();
    let swapper_address = swapper.coldkey.ss58_address();

    let funding = transfer(swapper_address.clone(), amount_tao(2));
    let funded = ctx
        .executor()
        .execute(&funding, &ctx.alice)
        .expect("fund swapper");
    assert_success(&funded);

    let swap = IntentCall::new(
        "swap_coldkey",
        SignerRole::Coldkey,
        "SubtensorModule",
        "swap_coldkey",
        record([("destination_coldkey", s(new_cold.clone()))]),
    );
    let result = Executor::new(&ctx.client)
        .execute(&swap, &swapper)
        .expect("coldkey swap submits");
    assert_success(&result);
    let successor = ctx
        .client
        .query(
            "SubtensorModule",
            "ColdkeySuccessor",
            &[s(swapper_address)],
            None,
        )
        .expect("coldkey successor read");
    assert_eq!(as_str(&successor), Some(new_cold.as_str()));
}

#[test]
fn test_key_association() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let intent = IntentCall::new(
        "associate_hotkey",
        SignerRole::Coldkey,
        "SubtensorModule",
        "try_associate_hotkey",
        record([("hotkey", s(ctx.alice.hotkey.ss58_address()))]),
    );
    let result = ctx
        .executor()
        .execute(&intent, &ctx.alice)
        .expect("association submits");
    assert_success(&result);
    let associated = ctx
        .client
        .query(
            "SubtensorModule",
            "AssociatedEvmAddress",
            &[u(netuid), u16v(0)],
            None,
        )
        .expect("associated EVM key read");
    assert!(matches!(associated, Value::Null));
}

#[test]
fn test_plan_simulates_real_fee() {
    let ctx = TestContext::new();
    let intent = transfer(ctx.bob.coldkey.ss58_address(), amount_tao(1));
    let plan = ctx
        .executor()
        .plan(&intent, &ctx.alice)
        .expect("transfer plans");
    assert!(plan.fee_rao.is_some_and(|fee| fee > 0));
}

#[test]
fn test_policy_blocks_with_live_fee() {
    let ctx = TestContext::new();
    let intent = transfer(ctx.bob.coldkey.ss58_address(), amount_tao(5));
    let policy = Policy {
        max_spend_rao: Some(amount_tao(1)),
        ..Policy::default()
    };
    let result = ctx
        .executor()
        .execute_with(&intent, &ctx.alice, Some(&policy), None, None, true);
    assert!(matches!(result, Err(CoreError::Policy(_))));
}

#[test]
fn test_spend_cap_blocks_value_movers() {
    let ctx = TestContext::new();
    let cap = Policy {
        max_spend_rao: Some(amount_tao(1)),
        ..Policy::default()
    };
    let transfer_stake = IntentCall::new(
        "transfer_stake",
        SignerRole::Coldkey,
        "SubtensorModule",
        "transfer_stake",
        record([
            ("destination_coldkey", s(ctx.bob.coldkey.ss58_address())),
            ("hotkey", s(ctx.bob.hotkey.ss58_address())),
            ("origin_netuid", u16v(1)),
            ("destination_netuid", u16v(1)),
            ("alpha_amount", u128v(amount_tao(1))),
        ]),
    )
    .spend(Spend::Unbounded)
    .touches([1]);
    let register = IntentCall::new(
        "register_subnet",
        SignerRole::Coldkey,
        "SubtensorModule",
        "register_network",
        record([("hotkey", s(ctx.alice.hotkey.ss58_address()))]),
    )
    .spend(Spend::Unbounded);
    let burned = IntentCall::new(
        "burned_register",
        SignerRole::Coldkey,
        "SubtensorModule",
        "burned_register",
        record([
            ("netuid", u16v(1)),
            ("hotkey", s(ctx.alice.hotkey.ss58_address())),
        ]),
    )
    .spend(Spend::Unbounded)
    .touches([1]);
    for intent in [&transfer_stake, &register, &burned] {
        let plan = ctx
            .executor()
            .plan_with_policy(intent, &ctx.alice, &cap)
            .expect("value mover plans");
        assert!(!plan.ok(), "spend cap did not block {}", intent.op);
    }
}

#[test]
fn test_netuid_allowlist_blocks_live() {
    let ctx = TestContext::new();
    let allow = Policy {
        allowed_netuids: Some(BTreeSet::from([1])),
        ..Policy::default()
    };
    let move_stake = IntentCall::new(
        "move_stake",
        SignerRole::Coldkey,
        "SubtensorModule",
        "move_stake",
        record([
            ("origin_hotkey", s(ctx.bob.hotkey.ss58_address())),
            ("destination_hotkey", s(ctx.bob.hotkey.ss58_address())),
            ("origin_netuid", u16v(1)),
            ("destination_netuid", u16v(2)),
            ("alpha_amount", u128v(amount_tao(1))),
        ]),
    )
    .touches([1, 2]);
    let plan = ctx
        .executor()
        .plan_with_policy(&move_stake, &ctx.alice, &allow)
        .expect("move stake plans");
    assert!(!plan.ok());

    let all = IntentCall::new(
        "unstake_all_alpha",
        SignerRole::Coldkey,
        "SubtensorModule",
        "unstake_all_alpha",
        record([("hotkey", s(ctx.bob.hotkey.ss58_address()))]),
    )
    .affects_all_subnets();
    let plan = ctx
        .executor()
        .plan_with_policy(&all, &ctx.alice, &allow)
        .expect("unstake all alpha plans");
    assert!(!plan.ok());
}

fn pending_multisig(ctx: &TestContext, account: &str, call_hash: &[u8; 32]) -> Value {
    ctx.client
        .query(
            "Multisig",
            "Multisigs",
            &[s(account), bytes(call_hash.to_vec())],
            None,
        )
        .expect("multisig storage read")
}

fn multisig_execute_intent(
    fixture: &MultisigFixture,
    signer_public: [u8; 32],
    call: Vec<u8>,
    timepoint: Option<Value>,
) -> IntentCall {
    IntentCall::new(
        "multisig_execute",
        SignerRole::Coldkey,
        "Multisig",
        "as_multi",
        record([
            ("threshold", u16v(fixture.threshold)),
            ("other_signatories", fixture.others(signer_public)),
            ("maybe_timepoint", timepoint.unwrap_or(Value::Null)),
            ("call", bytes(call)),
            ("max_weight", max_weight()),
        ]),
    )
}

#[test]
fn test_pending_op_open_read_cancel() {
    let ctx = TestContext::new();
    let alice = ctx.alice.coldkey.ss58_address();
    let bob = ctx.bob.coldkey.ss58_address();
    let fixture = MultisigFixture::new(&ctx.client, &[&alice, &bob], 2);
    let inner = transfer(bob.clone(), 100_000_000)
        .encode(&ctx.client)
        .expect("inner call composes");
    let hash = call_hash(&inner);
    let open = multisig_execute_intent(
        &fixture,
        ctx.alice.coldkey.public_key_bytes(),
        inner.clone(),
        None,
    );
    let _ = ctx
        .executor()
        .execute(&open, &ctx.alice)
        .expect("open multisig submits");

    let pending = pending_multisig(&ctx, &fixture.address, &hash);
    assert!(
        !matches!(pending, Value::Null),
        "no pending multisig operation"
    );
    let approvals = field(&pending, "approvals").expect("approvals field");
    assert!(value_contains_str(approvals, &alice));
    let when = field(&pending, "when").expect("timepoint").clone();

    let cancel = IntentCall::new(
        "multisig_cancel",
        SignerRole::Coldkey,
        "Multisig",
        "cancel_as_multi",
        record([
            ("threshold", u16v(fixture.threshold)),
            (
                "other_signatories",
                fixture.others(ctx.alice.coldkey.public_key_bytes()),
            ),
            ("timepoint", when),
            ("call_hash", bytes(hash.to_vec())),
        ]),
    );
    let result = ctx
        .executor()
        .execute(&cancel, &ctx.alice)
        .expect("cancel submits");
    assert_success(&result);
    assert!(matches!(
        pending_multisig(&ctx, &fixture.address, &hash),
        Value::Null
    ));
}

#[test]
fn test_account_object_m_of_n_executes() {
    let ctx = TestContext::new();
    let dave = Wallet::from_uris("//Dave", "//Dave//hot").expect("Dave wallet");
    let alice_address = ctx.alice.coldkey.ss58_address();
    let bob_address = ctx.bob.coldkey.ss58_address();
    let dave_address = dave.coldkey.ss58_address();
    let fixture = MultisigFixture::new(
        &ctx.client,
        &[&alice_address, &bob_address, &dave_address],
        2,
    );
    assert_eq!(fixture.threshold, 2);
    assert!(fixture.address.starts_with('5'));

    let funding = transfer(fixture.address.clone(), amount_tao(20));
    let result = ctx
        .executor()
        .execute(&funding, &ctx.alice)
        .expect("funding submits");
    assert_success(&result);

    let recipient = Wallet::from_uris("//Eve", "//Eve//hot")
        .expect("Eve wallet")
        .coldkey
        .ss58_address();
    let payout = transfer(recipient.clone(), amount_tao(5))
        .encode(&ctx.client)
        .expect("payout composes");
    let hash = call_hash(&payout);
    let before = ctx
        .client
        .balance_rao(&recipient)
        .expect("recipient balance");

    let first = multisig_execute_intent(
        &fixture,
        ctx.alice.coldkey.public_key_bytes(),
        payout.clone(),
        None,
    );
    let result = ctx
        .executor()
        .execute(&first, &ctx.alice)
        .expect("first approval submits");
    assert_success(&result);
    assert_eq!(
        ctx.client
            .balance_rao(&recipient)
            .expect("recipient balance"),
        before
    );

    let pending = pending_multisig(&ctx, &fixture.address, &hash);
    let when = field(&pending, "when").expect("timepoint").clone();
    let second = multisig_execute_intent(
        &fixture,
        ctx.bob.coldkey.public_key_bytes(),
        payout,
        Some(when),
    );
    let result = ctx
        .executor()
        .execute(&second, &ctx.bob)
        .expect("second approval submits");
    assert_success(&result);
    assert_eq!(
        ctx.client
            .balance_rao(&recipient)
            .expect("recipient balance")
            - before,
        amount_tao(5)
    );
}

#[test]
fn test_proxy_flow() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let alice = ctx.alice.coldkey.ss58_address();
    let bob = ctx.bob.coldkey.ss58_address();
    let charlie = Wallet::from_uris("//Charlie", "//Charlie//hot")
        .expect("Charlie wallet")
        .coldkey
        .ss58_address();

    let add = IntentCall::new(
        "add_proxy",
        SignerRole::Coldkey,
        "Proxy",
        "add_proxy",
        record([
            ("delegate", s(bob.clone())),
            ("proxy_type", proxy_type("Transfer")),
            ("delay", u32v(0)),
        ]),
    );
    let result = ctx
        .executor()
        .execute(&add, &ctx.alice)
        .expect("add proxy submits");
    assert_success(&result);
    let proxies = ctx
        .client
        .query("Proxy", "Proxies", &[s(alice.clone())], None)
        .expect("proxies read");
    let delegations = tuple(&proxies).first().expect("delegation list");
    assert!(value_contains_str(delegations, &bob));
    assert!(value_contains_str(delegations, "Transfer"));

    let alice_before = ctx.client.balance_rao(&alice).expect("Alice balance");
    let charlie_before = ctx.client.balance_rao(&charlie).expect("Charlie balance");
    let transfer = transfer(charlie.clone(), amount_tao(1));
    let result = ctx
        .executor()
        .execute_with(&transfer, &ctx.bob, None, Some(&alice), None, true)
        .expect("proxied transfer submits");
    assert_success(&result);
    assert_eq!(
        ctx.client.balance_rao(&charlie).expect("Charlie balance") - charlie_before,
        amount_tao(1)
    );
    assert_eq!(
        alice_before - ctx.client.balance_rao(&alice).expect("Alice balance"),
        amount_tao(1)
    );

    let filtered = add_stake(ctx.bob.hotkey.ss58_address(), netuid, amount_tao(1));
    let result = ctx
        .executor()
        .execute_with(&filtered, &ctx.bob, None, Some(&alice), None, true)
        .expect("filtered proxy call submits");
    assert!(!result.success);
    assert!(
        result.message.to_ascii_lowercase().contains("filter")
            || result
                .error
                .as_ref()
                .is_some_and(|error| error.semantic_code == "not_allowed")
    );

    let remove = IntentCall::new(
        "remove_proxy",
        SignerRole::Coldkey,
        "Proxy",
        "remove_proxy",
        record([
            ("delegate", s(bob.clone())),
            ("proxy_type", proxy_type("Transfer")),
            ("delay", u32v(0)),
        ]),
    );
    let result = ctx
        .executor()
        .execute(&remove, &ctx.alice)
        .expect("remove proxy submits");
    assert_success(&result);
    let proxies = ctx
        .client
        .query("Proxy", "Proxies", &[s(alice.clone())], None)
        .expect("proxies read");
    assert!(value_list(tuple(&proxies).first().expect("delegation list")).is_empty());

    let result = ctx
        .executor()
        .execute_with(&transfer, &ctx.bob, None, Some(&alice), None, true)
        .expect("removed proxy call returns typed outcome");
    assert!(!result.success);
    assert!(
        result.message.to_ascii_lowercase().contains("not a proxy")
            || result
                .error
                .as_ref()
                .is_some_and(|error| error.semantic_code == "not_proxy")
    );
}

#[test]
fn test_gamma_lifecycle() {
    const TAO_USD_PRICE: u64 = 400_000_000_000;
    const GAMMA: u128 = 1_000_000_000;
    let ctx = TestContext::new();
    let alice = ctx.alice.coldkey.ss58_address();
    let service = ctx.alice.hotkey.ss58_address();
    let execute = |intent: &IntentCall, wallet: &Wallet| {
        let result = ctx
            .executor()
            .execute(intent, wallet)
            .expect("call submits");
        assert_success(&result);
        result
    };
    let together = |calls: &[IntentCall]| execute_together(&ctx.client, calls, &ctx.alice);
    let sudo = |function: &str, params: Value| {
        let inner = ctx
            .client
            .compose_call("AdminUtils", function, &params)
            .expect("admin call composes");
        IntentCall::new(
            "raw_sudo",
            SignerRole::Coldkey,
            "Sudo",
            "sudo",
            record([("call", bytes(inner))]),
        )
        .raw()
    };
    let gamma = |function: &str, params: Value| {
        IntentCall::new(
            function,
            SignerRole::Coldkey,
            "SubtensorModule",
            function,
            params,
        )
    };
    let feed = || {
        let price = record([("price", u64v(TAO_USD_PRICE))]);
        gamma("feed_tao_usd_price", price)
    };
    let associate = |hotkey: &str| gamma("try_associate_hotkey", record([("hotkey", s(hotkey))]));
    let read = |method: &str, params: &[Value]| {
        ctx.client
            .runtime_call("GammaRuntimeApi", method, params, None)
            .unwrap_or_else(|error| panic!("{method}: {error}"))
    };
    // The hotkey, holding no TAO, spends at the service for free.
    let spend = |netuid: u16, wallet: &Wallet, amount: u128| {
        let call = IntentCall::new(
            "spend_gamma",
            SignerRole::Hotkey,
            "SubtensorModule",
            "spend_gamma",
            record([
                ("service", s(service.clone())),
                ("netuid", u(netuid)),
                ("amount", u128v(amount)),
            ]),
        );
        let result = execute(&call, wallet);
        value_u128(
            event_attributes(&result, "SubtensorModule", "GammaSpent").expect("GammaSpent"),
            "amount",
        )
    };
    let spent = |netuid: u16, hotkey: &str| {
        let params = [u(netuid), s(service.clone()), s(hotkey)];
        let spent = ctx
            .client
            .query("SubtensorModule", "GammaSpent", &params, None)
            .expect("spent read");
        as_u128(&spent).expect("spent")
    };
    let balance = |netuid: u16, hotkey: &str| {
        let info = read("get_gamma_deposit", &[u(netuid), s(hotkey)]);
        value_u128(field(&info, "deposit").expect("deposit"), "balance")
    };

    let api_wallet = random_wallet();
    let api_key = api_wallet.hotkey.ss58_address();
    let moved_wallet = random_wallet();
    let moved_key = moved_wallet.hotkey.ss58_address();
    let staked_key = random_wallet().hotkey.ss58_address();

    // Registering a subnet and starting it takes as long as the global set-up
    // and the first price, and neither needs the other.
    let netuid = thread::scope(|scope| {
        let netuid = scope.spawn(|| ctx.owned_subnet());
        together(&[
            sudo(
                "sudo_set_admin_freeze_window",
                record([("window", u16v(0))]),
            ),
            sudo(
                "sudo_set_tao_usd_price_oracle",
                record([("oracle", s(alice.clone()))]),
            ),
            associate(&api_key),
            associate(&moved_key),
            associate(&staked_key),
        ]);
        // The price feed has to work before gamma is enabled.
        execute(&feed(), &ctx.alice);
        execute(
            &sudo("sudo_set_gamma_enabled", record([("enabled", boolv(true))])),
            &ctx.alice,
        );
        netuid.join().expect("owned subnet")
    });

    // The owner enables its subnet.
    let enable = IntentCall::new(
        "set_hyperparameter",
        SignerRole::Coldkey,
        "AdminUtils",
        "sudo_set_subnet_gamma_enabled",
        record([("netuid", u(netuid)), ("enabled", boolv(true))]),
    );

    // The owner's coldkey publishes the owner hotkey's service.
    let url = "https://example.com/services.json";
    let publish = IntentCall::new(
        "set_service",
        SignerRole::Coldkey,
        "SubtensorModule",
        "set_service",
        record([
            ("netuid", u(netuid)),
            ("hotkey", s(service.clone())),
            ("url", bytes(url)),
        ]),
    );
    let results = together(&[enable, publish]);
    assert!(event_attributes(&results[1], "SubtensorModule", "ServiceSet").is_some());
    let published = ctx
        .client
        .query(
            "SubtensorModule",
            "Services",
            &[u(netuid), s(service.clone())],
            None,
        )
        .expect("service read");
    assert_eq!(
        field(&published, "url").and_then(text_bytes).as_deref(),
        Some(url)
    );

    // Mint with TAO against the quote; the pool can move by a block's emission.
    let amount = amount_tao(10);
    let quote = read("sim_mint_gamma", &[u(netuid), u128v(amount)]);
    let quoted = as_u128(&tuple(field(&quote, "Ok").expect("quote"))[2]).expect("quoted gamma");
    let mint = gamma(
        "mint_gamma",
        record([
            ("hotkey", s(api_key.clone())),
            ("netuid", u(netuid)),
            ("amount", u128v(amount)),
            ("min_amount_out", u128v(quoted / 100 * 99)),
            ("daily_spend_cap", Value::Null),
        ]),
    );
    let result = execute(&mint, &ctx.alice);
    let minted = event_attributes(&result, "SubtensorModule", "GammaMinted").expect("GammaMinted");
    let minted_gamma = value_u128(minted, "gamma");
    assert_eq!(value_u128(minted, "tao"), amount);
    assert!(minted_gamma.abs_diff(quoted) <= quoted / 100);
    assert_eq!(balance(netuid, &api_key), minted_gamma);

    let terms = |function: &str, name: &str, value: Value, hotkey: &str| {
        let params = record([("hotkey", s(hotkey)), ("netuid", u(netuid)), (name, value)]);
        gamma(function, params)
    };
    let alice_hot = ctx.alice.hotkey.ss58_address();
    together(&[
        terms(
            "set_gamma_deposit_daily_spend_cap",
            "daily_spend_cap",
            u128v(GAMMA),
            &api_key,
        ),
        // For the mint with stake at the end.
        add_stake(alice_hot.clone(), netuid, amount_tao(10)),
    ]);
    assert_eq!(spend(netuid, &api_wallet, GAMMA), GAMMA);
    assert_eq!(balance(netuid, &api_key), minted_gamma - GAMMA);
    assert_eq!(spent(netuid, &api_key), GAMMA);

    let moving = gamma(
        "move_gamma",
        record([
            ("origin_hotkey", s(api_key.clone())),
            ("destination_hotkey", s(moved_key.clone())),
            ("netuid", u(netuid)),
            ("amount", u128v(u128::from(u64::MAX))),
        ]),
    );
    let result = execute(&moving, &ctx.alice);
    assert!(event_attributes(&result, "SubtensorModule", "GammaDepositClosed").is_some());
    assert!(matches!(
        read("get_gamma_deposit", &[u(netuid), s(api_key.clone())]),
        Value::Null
    ));
    let moved = read("get_gamma_deposit", &[u(netuid), s(moved_key.clone())]);
    let terms_moved = field(&moved, "deposit").expect("deposit");
    let daily_spend_cap = field(terms_moved, "daily_spend_cap").expect("daily spend cap");
    assert_eq!(value_u128(daily_spend_cap, "cap"), GAMMA);
    assert_eq!(value_u128(terms_moved, "balance"), minted_gamma - GAMMA);

    execute(
        &terms(
            "set_gamma_deposit_daily_spend_cap",
            "daily_spend_cap",
            Value::Null,
            &moved_key,
        ),
        &ctx.alice,
    );
    assert_eq!(
        spend(netuid, &moved_wallet, minted_gamma - GAMMA),
        minted_gamma - GAMMA
    );
    assert_eq!(balance(netuid, &moved_key), 0);
    assert_eq!(spent(netuid, &moved_key), minted_gamma - GAMMA);
    let close = gamma(
        "close_gamma_deposit",
        record([("hotkey", s(moved_key.clone())), ("netuid", u(netuid))]),
    );
    let results = together(&[close, feed()]);
    assert!(event_attributes(&results[0], "SubtensorModule", "GammaDepositClosed").is_some());

    let alpha = amount_tao(1);
    assert!(field(
        &read("sim_mint_gamma_with_stake", &[u(netuid), u128v(alpha)]),
        "Ok"
    )
    .is_some());
    let mint = gamma(
        "mint_gamma_with_stake",
        record([
            ("origin_hotkey", s(alice_hot)),
            ("destination_hotkey", s(staked_key.clone())),
            ("netuid", u(netuid)),
            ("alpha_amount", u128v(alpha)),
            ("min_amount_out", u128v(0)),
            ("daily_spend_cap", Value::Null),
        ]),
    );
    let result = execute(&mint, &ctx.alice);
    let minted = event_attributes(&result, "SubtensorModule", "GammaMinted").expect("GammaMinted");
    assert_eq!(value_u128(minted, "tao"), 0);
    assert_eq!(value_u128(minted, "alpha"), alpha);
    assert!(event_attributes(&result, "SubtensorModule", "AlphaBurned").is_some());

    let deposits = read("get_gamma_deposits_for_coldkey", &[s(alice.clone())]);
    assert!(value_contains_str(&deposits, &staked_key));
    assert!(!value_contains_str(&deposits, &moved_key));
}

#[test]
fn test_block_number() {
    let ctx = TestContext::new();
    assert!(ctx.client.block_number().expect("block number") > 0);
}

#[test]
fn test_subnets_all_batched() {
    let ctx = TestContext::new();
    let subnets = ctx.client.subnets(None).expect("subnets read");
    assert!(subnets.len() >= 2);
    assert!(subnets
        .windows(2)
        .all(|pair| pair[0].netuid < pair[1].netuid));
}

#[test]
fn test_balance_and_existential_deposit() {
    let ctx = TestContext::new();
    assert!(
        ctx.client
            .balance_rao(&ctx.alice.coldkey.ss58_address())
            .expect("Alice balance")
            > 0
    );
    assert!(ctx.client.existential_deposit_rao().expect("ED") > 0);
}

#[test]
fn test_generic_accessors_over_generated_descriptors() {
    let ctx = TestContext::new();
    let tempo = ctx
        .client
        .query("SubtensorModule", "Tempo", &[u16v(1)], None)
        .expect("Tempo read");
    assert!(as_u128(&tempo).is_some());
    let ed = ctx
        .client
        .constant("Balances", "ExistentialDeposit")
        .expect("ED constant");
    assert!(as_u128(&ed).is_some_and(|value| value > 0));
    let neurons = ctx
        .client
        .runtime_call("NeuronInfoRuntimeApi", "get_neurons_lite", &[u16v(1)], None)
        .expect("neurons runtime call");
    assert!(matches!(neurons, Value::List(_)));
}

#[test]
fn test_reads_catalog_nonempty() {
    let ctx = TestContext::new();
    assert!(ctx.client.read_catalog().len() >= 12);
}

#[test]
fn test_typed_reads() {
    let ctx = TestContext::new();
    let hp = ctx
        .client
        .subnet_hyperparameters_typed(1, None)
        .expect("hyperparameters read");
    assert!(matches!(
        hyperparameter(&hp, "tempo"),
        Some(SubnetHyperparameterValue::U16(_))
    ));
    assert!(
        hyperparameter(&hp, "burn_half_life").is_some(),
        "v3 hyperparams must include burn_half_life; got {hp:#?}"
    );
    let flattened = ctx
        .client
        .subnet_hyperparameters(1, None)
        .expect("flattened hyperparameters read");
    assert!(field(&flattened, "tempo").is_some());
    assert!(field(&flattened, "burn_half_life").is_some());

    let rate = ctx
        .client
        .query("SubtensorModule", "WeightsSetRateLimit", &[u16v(1)], None)
        .expect("weights rate limit read");
    assert!(as_u128(&rate).is_some());

    let metagraph = ctx.client.metagraph(1, None).expect("metagraph read");
    assert!(field(&metagraph, "hotkeys").is_some());

    let positions = ctx
        .client
        .runtime_call(
            "StakeInfoRuntimeApi",
            "get_stake_info_for_coldkey",
            &[s(ctx.alice.coldkey.ss58_address())],
            None,
        )
        .expect("stake positions read");
    assert!(matches!(positions, Value::List(_)));

    let children = ctx
        .client
        .query(
            "SubtensorModule",
            "ChildKeys",
            &[s(ctx.alice.hotkey.ss58_address()), u16v(1)],
            None,
        )
        .expect("children read");
    assert!(matches!(children, Value::List(_)));
}

#[test]
fn test_quote_stake_slippage_and_fee() {
    let ctx = TestContext::new();
    let quote = ctx
        .client
        .quote_stake(1, amount_tao(1), None)
        .expect("stake quote");
    assert!(quote.alpha_amount > 0);
    assert!(quote.tao_fee <= quote.tao_amount);
}

#[test]
fn test_metagraph_fast_path_matches_runtime() {
    let ctx = TestContext::new();
    let fast = ctx.client.neurons(1, None).expect("fast neurons read");
    let raw = ctx
        .client
        .runtime_call("NeuronInfoRuntimeApi", "get_neurons_lite", &[u16v(1)], None)
        .expect("raw neurons read");
    assert_eq!(fast.len(), value_list(&raw).len());
    assert!(fast
        .iter()
        .all(|neuron| field(neuron, "hotkey").and_then(as_str).is_some()));
}

#[test]
fn test_snapshot_pins_reads_to_one_block() {
    let ctx = TestContext::new();
    let snapshot = ctx.client.at(None).expect("snapshot");
    assert!(snapshot.block_number > 0);
    let live = ctx
        .client
        .runtime_call("NeuronInfoRuntimeApi", "get_neurons_lite", &[u16v(1)], None)
        .expect("live neurons");
    let pinned = snapshot
        .runtime_call("NeuronInfoRuntimeApi", "get_neurons_lite", &[u16v(1)])
        .expect("pinned neurons");
    assert_eq!(value_list(&live).len(), value_list(&pinned).len());
    assert!(
        snapshot
            .balance_rao(&ctx.alice.coldkey.ss58_address())
            .expect("pinned balance")
            > 0
    );
}

#[test]
fn test_leases_read() {
    let ctx = TestContext::new();
    let leases = ctx
        .client
        .query_map("SubtensorModule", "SubnetLeases", &[], None)
        .expect("leases read");
    assert!(leases.iter().all(|(key, _)| as_u128(key).is_some()));
    let missing = ctx
        .client
        .query("SubtensorModule", "SubnetLeases", &[u32v(999_999)], None)
        .expect("missing lease read");
    assert!(matches!(missing, Value::Null));
}

#[test]
fn test_block_subscription_streams_increasing_headers() {
    let ctx = TestContext::new();
    let mut blocks = ctx.client.blocks(false);
    let first = blocks
        .next()
        .expect("first header")
        .expect("first header result");
    let second = blocks
        .next()
        .expect("second header")
        .expect("second header result");
    assert!(second.number >= first.number);
}

#[test]
fn test_transfer_moves_exactly_the_amount() {
    let ctx = TestContext::new();
    #[cfg(feature = "pq-prover")]
    let migration = start_default_rotating_migration_proof(ctx.client.genesis_hash());
    let bob = ctx.bob.coldkey.ss58_address();
    let before = ctx.client.balance_rao(&bob).expect("Bob balance");
    let result = ctx
        .executor()
        .execute(&transfer(bob.clone(), amount_tao(3)), &ctx.alice)
        .expect("transfer submits");
    assert_success(&result);
    assert_eq!(
        ctx.client.balance_rao(&bob).expect("Bob balance") - before,
        amount_tao(3)
    );
    #[cfg(feature = "pq-prover")]
    default_rotating_migration_preserves_received_funds_and_authorizes_during_freeze(
        &ctx, migration,
    );
}

#[test]
fn test_add_stake_increases_stake() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let cold = ctx.alice.coldkey.ss58_address();
    let hot = ctx.alice.hotkey.ss58_address();
    let before = ctx
        .client
        .stake_rao(&cold, &hot, netuid, None)
        .expect("stake read");
    let result = ctx
        .executor()
        .execute(&add_stake(hot.clone(), netuid, amount_tao(10)), &ctx.alice)
        .expect("stake submits");
    assert_success(&result);
    let after = ctx
        .client
        .stake_rao(&cold, &hot, netuid, None)
        .expect("stake read");
    assert!(after > before);
}

#[test]
fn test_delegation_lifecycle() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let cold = ctx.alice.coldkey.ss58_address();
    let hot = ctx.alice.hotkey.ss58_address();
    let _ = ctx
        .executor()
        .execute(&root_register(hot.clone()), &ctx.alice);

    let delegate = ctx
        .client
        .runtime_call(
            "DelegateInfoRuntimeApi",
            "get_delegate",
            &[s(hot.clone())],
            None,
        )
        .expect("delegate read");
    assert!(!matches!(delegate, Value::Null));
    assert!(value_contains_str(&delegate, &hot));

    let delegates = ctx
        .client
        .runtime_call("DelegateInfoRuntimeApi", "get_delegates", &[], None)
        .expect("delegates read");
    assert!(value_list(&delegates)
        .iter()
        .any(|delegate| value_contains_str(delegate, &hot)));

    let current = ctx
        .client
        .query("SubtensorModule", "Delegates", &[s(hot.clone())], None)
        .expect("take read");
    let current = as_u128(&current).unwrap_or_default();
    let minimum = ctx
        .client
        .query("SubtensorModule", "MinDelegateTake", &[], None)
        .expect("min take read");
    let maximum = ctx
        .client
        .query("SubtensorModule", "MaxDelegateTake", &[], None)
        .expect("max take read");
    assert!(as_u128(&minimum).unwrap_or_default() <= current);
    assert!(current <= as_u128(&maximum).unwrap_or(u128::from(u16::MAX)));

    let target = current
        .saturating_sub(1_000)
        .max(current / 2)
        .min(u128::from(u16::MAX));
    if target != current {
        let target_u16 = u16::try_from(target).expect("delegate take fits u16");
        let set_take =
            IntentCall::set_take(&ctx.client, hot.clone(), target_u16).expect("set take intent");
        let result = ctx
            .executor()
            .execute(&set_take, &ctx.alice)
            .expect("set take submits");
        assert_success(&result);
        let after = ctx
            .client
            .query("SubtensorModule", "Delegates", &[s(hot.clone())], None)
            .expect("take read");
        assert_eq!(as_u128(&after), Some(target));
    }

    let nominations = ctx
        .client
        .runtime_call(
            "DelegateInfoRuntimeApi",
            "get_delegated",
            &[s(cold.clone())],
            None,
        )
        .expect("delegated nominations");
    assert!(value_list(&nominations).iter().any(|nomination| {
        let Value::Tuple(parts) = nomination else {
            return false;
        };
        let Some(delegate) = parts.first() else {
            return false;
        };
        let Some(position) = parts.get(1) else {
            return false;
        };
        let values = match position {
            Value::Tuple(values) | Value::List(values) => values,
            _ => return false,
        };
        value_contains_str(delegate, &hot)
            && values.first().and_then(as_u128) == Some(u128::from(netuid))
            && values.get(1).and_then(as_u128).unwrap_or_default() > 0
    }));

    let by_coldkey = ctx
        .client
        .runtime_call(
            "StakeInfoRuntimeApi",
            "get_stake_info_for_coldkeys",
            &[Value::List(vec![s(cold.clone())])],
            None,
        )
        .expect("batched stake positions");
    assert!(value_list(&by_coldkey).iter().any(|entry| {
        let Value::Tuple(parts) = entry else {
            return false;
        };
        parts
            .first()
            .is_some_and(|value| value_contains_str(value, &cold))
            && parts.get(1).is_some_and(|positions| {
                value_list(positions).iter().any(|position| {
                    field(position, "netuid").and_then(as_u128) == Some(u128::from(netuid))
                })
            })
    }));

    let positions = ctx
        .client
        .runtime_call(
            "StakeInfoRuntimeApi",
            "get_stake_info_for_coldkey",
            &[s(cold)],
            None,
        )
        .expect("stake positions");
    assert!(value_list(&positions).iter().any(|position| {
        field(position, "netuid").and_then(as_u128) == Some(u128::from(netuid))
            && field(position, "stake")
                .and_then(as_u128)
                .unwrap_or_default()
                > 0
    }));
}

#[test]
fn test_owned_subnet_is_registered() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let subnets = ctx.client.subnets(None).expect("subnets read");
    assert!(subnets.iter().any(|subnet| subnet.netuid == netuid));

    let metagraph = ctx
        .client
        .metagraph(netuid, None)
        .expect("owned metagraph read");
    assert!(
        field(&metagraph, "hotkeys")
            .is_some_and(|hotkeys| value_contains_str(hotkeys, &ctx.alice.hotkey.ss58_address())),
        "owned subnet metagraph did not contain Alice's hotkey: {metagraph:#?}"
    );
}

#[test]
fn test_serving_endpoints() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let tls = IntentCall::new(
        "serve_axon_tls",
        SignerRole::Hotkey,
        "SubtensorModule",
        "serve_axon_tls",
        record([
            ("netuid", u(netuid)),
            ("version", u32v(1)),
            ("ip", u128v(3_405_803_781)),
            ("port", u16v(8_091)),
            ("ip_type", u8v(4)),
            ("protocol", u8v(4)),
            ("placeholder1", u8v(0)),
            ("placeholder2", u8v(0)),
            ("certificate", bytes(vec![0xab; 32])),
        ]),
    )
    .touches([netuid]);
    let result = ctx
        .executor()
        .execute(&tls, &ctx.alice)
        .expect("TLS axon submission");
    assert_success(&result);

    let prometheus = IntentCall::new(
        "serve_prometheus",
        SignerRole::Hotkey,
        "SubtensorModule",
        "serve_prometheus",
        record([
            ("netuid", u(netuid)),
            ("version", u32v(1)),
            ("ip", u128v(3_405_803_781)),
            ("port", u16v(9_090)),
            ("ip_type", u8v(4)),
        ]),
    )
    .touches([netuid]);
    let result = ctx
        .executor()
        .execute(&prometheus, &ctx.alice)
        .expect("Prometheus submission");
    assert_success(&result);
}

#[test]
fn test_owner_sets_hyperparameter() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let intent = IntentCall::set_hyperparameter(netuid, "immunity_period", u16v(42))
        .expect("owner-settable hyperparameter");
    let result = ctx
        .executor()
        .execute(&intent, &ctx.alice)
        .expect("hyperparameter submission");
    let hyperparameters = ctx
        .client
        .subnet_hyperparameters_typed(netuid, None)
        .expect("hyperparameters read");
    let applied = hyperparameter(&hyperparameters, "immunity_period")
        == Some(&SubnetHyperparameterValue::U16(42));
    let message = result.message.to_lowercase();
    let throttled = !result.success
        && ["rate limit", "prohibited", "freeze"]
            .iter()
            .any(|needle| message.contains(needle));
    assert!(
        applied || throttled,
        "success={} message={} hyperparameters={hyperparameters:#?}",
        result.success,
        result.message
    );
}

#[test]
fn test_unsettable_hyperparameter_rejected_at_construction() {
    assert!(IntentCall::set_hyperparameter(1, "tempo", u16v(1)).is_err());
}

#[test]
fn test_identity_coldkey_and_subnet() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let coldkey = ctx.alice.coldkey.ss58_address();

    let identity = IntentCall::new(
        "set_identity",
        SignerRole::Coldkey,
        "SubtensorModule",
        "set_identity",
        record([
            ("name", bytes(b"E2E Alice".to_vec())),
            ("url", bytes(b"https://a.example".to_vec())),
            ("github_repo", bytes(Vec::new())),
            ("image", bytes(Vec::new())),
            ("discord", bytes(Vec::new())),
            ("description", bytes(Vec::new())),
            ("additional", bytes(Vec::new())),
        ]),
    );
    let result = ctx
        .executor()
        .execute(&identity, &ctx.alice)
        .expect("identity submission");
    assert_success(&result);
    let stored = ctx
        .client
        .query("SubtensorModule", "IdentitiesV2", &[s(coldkey)], None)
        .expect("identity read");
    assert_eq!(
        field(&stored, "name").and_then(text_bytes).as_deref(),
        Some("E2E Alice")
    );

    let subnet_identity = IntentCall::new(
        "set_subnet_identity",
        SignerRole::Coldkey,
        "SubtensorModule",
        "set_subnet_identity",
        subnet_identity_params(netuid, "e2e-net"),
    )
    .touches([netuid]);
    let result = ctx
        .executor()
        .execute(&subnet_identity, &ctx.alice)
        .expect("subnet identity submission");
    assert_success(&result);
    let stored = ctx
        .client
        .query("SubtensorModule", "SubnetIdentitiesV3", &[u(netuid)], None)
        .expect("subnet identity read");
    assert_eq!(
        field(&stored, "subnet_name")
            .and_then(text_bytes)
            .as_deref(),
        Some("e2e-net")
    );
}

#[test]
fn test_auto_stake_destination() {
    let ctx = TestContext::new();
    let netuid = ctx.owned_subnet();
    let coldkey = ctx.alice.coldkey.ss58_address();
    let hotkey = ctx.alice.hotkey.ss58_address();
    let intent = IntentCall::new(
        "set_auto_stake",
        SignerRole::Coldkey,
        "SubtensorModule",
        "set_coldkey_auto_stake_hotkey",
        record([("netuid", u(netuid)), ("hotkey", s(hotkey.clone()))]),
    )
    .touches([netuid]);
    let _ = ctx.executor().execute(&intent, &ctx.alice);
    let destination = ctx
        .client
        .query(
            "SubtensorModule",
            "AutoStakeDestination",
            &[s(coldkey), u(netuid)],
            None,
        )
        .expect("auto-stake destination read");
    assert_eq!(as_str(&destination), Some(hotkey.as_str()));
}
