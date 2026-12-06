# Rolling commitment progress

- Base: `701e23a63f9ccce853a08fdf38d49a6f1abe9efb` (`pq-seed-proofs`).
- Branch: `pq-rolling-commitment`.
- Authorized destination after a green matrix and local E2E was previously `origin/pq-key-migration`; the final 2026-12-06 instruction is **do not push**. Parent will push. No push has been made.
- No `pq-full` SHA was supplied: `spec_version` remains 498 and new calls/errors are appended.
- Existing protected runtime/regression tests remain unchanged. New tests are in `runtime/tests/pq_rolling_commitment.rs` and `sdk/python/tests/unit/test_rolling_commitment_wallet.py`. The new `runtime/tests/pq_evm_enforcement.rs` is absent from base and has no protected marker; its later changes are limited to checked lint repairs and formatting.

## Status

Generic algorithm-tagged migration commitments preserve legacy raw-public-key verification and also accept the regenerated tagged ML-DSA journals. Legacy calls keep their immediate bindings; the new generic calls store commitments. P-384 deterministic derivation, bounded recovery, rotation, pool dependency tags, ML-DSA reveal, SDK/PyO3/Python signing, native/H160 mirrors, and classical-authorization enforcement are implemented. Rotation and reveal persist after failed dispatch; new production Executive tests cover both.

There is deliberately no commitment-possession proof: migration proves control of the legacy account and commits to the selected successor. EC/zk account-owner authorization is the intended trust boundary. This does not claim that a supplied PQ key is seed-recoverable.

The H160 commitment binds the SCALE `(domain, genesis, H160, commitment)` message with secp256k1 over `Keccak256(message)`, without EIP-191. This is distinct from the retained legacy EIP-191 binding. Committed H160 addresses reject classical ECDSA authorization both before reveal and during rolling use.

## Rebuilt guests

All three Docker ELFs were rebuilt and `reproducible-build.sh verify --all` and `check-guest-pins.sh` passed on 2026-12-05 UTC.

- Mini-secret: `46f41ef9a6d4d26d7351484b7fe10468aab027490cd3cdbe47f8e7237db1a200`
- Ledger: `1046db446d4ab0730c93757a87b9e5adb32a0a22f6efa082f3b74429e0a09127`
- EVM: `0d3644b45079827b55297cdf59d5b297efeecd3260240ca74adea37eb91b3095`

Real receipt fixtures were regenerated sequentially. The rolling P-384 receipt was generated locally in 70.971 seconds (223,371-byte Borsh receipt); its runtime verifier and tamper rejection test passed. The mini-secret receipt was regenerated in 266.232 seconds (223,371 bytes), the Ledger receipt in 508.761 seconds (223,371 bytes), and the EVM receipt in 616.383 seconds (223,347 bytes). All exact runtime verifier tests passed, including tamper, wrong-genesis, and cross-image rejection where applicable. The final run also asserts that each journal contains the exact tagged commitment of the exported public key; an earlier run retained the old journal sidecar despite replacing its receipt. No remote prover was used, and only one prover ran at a time.

## Validation and remaining work

- Core suite: 152 passed, one GPU test ignored. Ordinary pallet suite: 34 passed.
- Earlier focused Python rolling-wallet, EVM CLI, and announced-execution suite: 54 passed in 11.09 seconds on 2026-12-05 UTC. The final offline/PQ/EVM routing subset passed 27 tests; the hashed-account signing subset passed 226 tests on the stable default native module.
- Pallet benchmarks with `runtime-benchmarks,risc0-verifier`: all 16 passed, including the three legacy calls with regenerated tagged receipts accepted by their raw-public-key compatibility paths. Complete actual encoded sizes: rolling 522 bytes, sr25519 409 bytes, bound ML-DSA 3,720 bytes, and ML-DSA reveal 5,642 bytes for a 300-byte `System.remark`.
- `cargo fmt --check --all` and `git diff --check` passed; no unrelated vendored formatting drift was changed.
- Generated SDK bindings and error docs were regenerated and their drift/name checks passed. The repository-configured Ruff check/format check passed. The offline dependency overlay did not modify `sdk/python/uv.lock`.
- Clippy's six new panicking crypto paths were replaced by `CoreError` propagation or fixed-size copies. The resulting core/PyO3 targeted Clippy run, 34 ordinary pallet tests, two deterministic P-384 tests, and all **five** production Executive tests passed after those changes.
- Removed an invented P-384 weight constant. The added weight methods now only reuse existing measured operations or their existing verification weight, with explicit local-provisional annotations; reference measurements remain mandatory.
- Native PyO3 bindings now build with rolling signing and tagged H160 helpers. Default native features contain `ledger` only; `pq-prover` remains opt-in and the existing opt-in test passes.
- The H160 hashed-alias guard now rejects both committed-only and revealed accounts. Its new production Executive test also checks the guard before and after reveal and funds the actual mapped account for fee payment.
- The CLI non-proof commitment precheck now returns the queried commitment rather than an undefined local, so `wallet migrate --type p384-rolling` can reach submission.
- Static review identified committed-H160 enforcement, generic wallet authority refresh, benchmark journal offsets/signature domain, and stale guest-test symbols. Those implementation issues were corrected and targeted-tested.
- Integration correction: rolling authorization now provides only its next-commitment pool tag. Requiring the current commitment made the first valid PQ EVM transaction remain `future`; ordinary nonce tags already provide sequencing. Repeated authority recovery retains seed-bearing state, and PQ EVM clears the nonce cache after inclusion so subsequent calls see Frontier's extra EVM nonce increment.
- Python routing correction: authenticated PQ migration is selected through the private signer path rather than unconditional wire-type 4/5 exemptions. Raw offline hashed-account preparation again fails early with its synchronization error, and the existing prover opt-in test passes.
- Final Python, local-chain, Clippy, preflight, and commit outcomes are recorded below; failures and incomplete gates are not counted as passes.
- Targeted benchmark definitions exist. Provisional weight aliases/constants are not measured reference weights and must not be described as deployment-ready. Reference hardware must supply the final measurements.

## Committed-tree validation, 2026-12-06 UTC

Implementation commits `4c63ff608` through `c36e90958` contain the production code, guest artifacts, SDK, documentation and task-owned tests. No existing file under `runtime/tests/` was modified; only the new `pq_rolling_commitment.rs` was added.

The benchmark configuration is frozen: the original production benchmark module uses `Risc0Verifier` for its generated real-receipt tests in a benchmark-only mock runtime. Ordinary tests retain `MockVerifier`. Without the verifier feature, a receipt-independent benchmark module covers binding, EVM, freeze, signature, reveal and extension paths. This follows FRAME v2 discarding per-function cfg attributes when generating self-tests.

Observed before the commit sequence:

- `cargo test -p pallet-pq-keys --all-features`: 54 passed, zero failed.
- `cargo test -p pallet-pq-keys`: 34 passed, zero failed.
- `cargo test -p node-subtensor-runtime --test pq_rolling_commitment`: five passed, zero failed.
- Core default: 152 passed, one ignored; all-features: 155 passed, three opt-in local CPU proof tests ignored. Six password-environment tests and two strict-verification tests passed in each configuration.
- Actual complete length-prefixed sample extrinsics with a 300-byte `System.remark`: rolling 522 bytes; sr25519 409 bytes; bound ML-DSA 3,720 bytes; ML-DSA reveal 5,642 bytes. Rolling variant/signature delta: 113 bytes.
- Local rolling commitment indices 0 through 4 were observed, including rotation after a failed dispatch; a stale rolling key was rejected with `Invalid Transaction: Transaction has a bad signature`. Failed first ML-DSA reveal persisted the exact public key, and the revealed key subsequently signed successfully.
- All weights remain explicitly provisional aliases, not measurements on this host. Reference-hardware measurements are required.

Serial final checks are recorded below with exact commands and results. No command result is inferred from a compile alone.

## Serial validation results, 2026-12-06 UTC

All commands ran from the repository root unless their manifest is explicitly relative to `sdk/python`.

- `cargo check --workspace`: passed in 8m 32s.
- `env -u SKIP_WASM_BUILD cargo check -p node-subtensor-runtime --locked`: passed in 2m 23s, including the runtime Wasm build.
- `SKIP_WASM_BUILD=1 cargo check -p node-subtensor-runtime --features runtime-benchmarks --locked`: passed.
- `env -u SKIP_WASM_BUILD cargo check -p node-subtensor-runtime --features try-runtime --locked`: passed, including the try-runtime Wasm build.
- `cargo test --manifest-path sdk/bittensor-core/Cargo.toml`: 152 passed, one ignored, zero failed. The separate six password-environment tests and two strict-verification tests also passed.
- `cargo test --manifest-path sdk/bittensor-core/Cargo.toml --all-features`: 155 passed, three opt-in local CPU proof tests ignored, zero failed. The same eight separate environment/strict-verification tests passed.
- `SKIP_WASM_BUILD=1 INSTA_UPDATE=no cargo test --manifest-path pallets/pq-keys/Cargo.toml`: **34 passed, zero failed**, zero doc tests.
- `cargo test --manifest-path pallets/pq-keys/Cargo.toml --all-features`: **55 passed, zero failed**, zero doc tests. This includes all real legacy/tagged receipt checks and generated benchmark self-tests.
- `SKIP_WASM_BUILD=1 INSTA_UPDATE=no cargo test --manifest-path runtime/Cargo.toml`: **731 passed, one ignored, zero failed** across 25 test targets. Runtime lib: 254 passed; fee baseline: 331 passed; protected legacy mini-secret migration: three passed; new rolling commitment: five passed; protected Ledger/EVM seed proof: two passed; PQ EVM enforcement: two passed. `INSTA_UPDATE=no` was used and no baseline changed.
- `tools/pq-migration-prover/check-guest-pins.sh`: passed for all three rebuilt guests. Embedded ELF hashes, SDK IDs, runtime IDs, and recomputed image IDs agree.
- `git diff --check 701e23a63f9ccce853a08fdf38d49a6f1abe9efb`: passed after removing a trailing blank line in this report.

The complete-runtime failures found during this serial sequence were production/fixture compatibility defects, not test changes. The five commitment calls were added to `ColdkeySwapCalls`; canonical legacy mini-secret, Ledger, and EVM raw-public-key journals/receipts were restored byte-for-byte; tagged fixtures use explicit `commitment` filenames; and each original statement's legacy image ID was retained only for its legacy verification path. No existing runtime test was edited. Focused legacy mini-secret tests passed three, focused Ledger/EVM Executive tests passed two, and the subsequent full runtime suite passed.

## Receipt and commit record

Canonical legacy receipt fixtures remain byte-identical to base `701e23a63f9ccce853a08fdf38d49a6f1abe9efb`; tagged commitment receipts and journals have separate filenames. Rebuilt guest pins are listed above. Retained legacy statement image IDs are:

- Mini-secret: `533b087dc6ce9343d211623eb9e0bc82a330791479f1fdd321df19b2e8c41acc`.
- Ledger: `697decca6b933c3fa0b633c45af40bde6a8c20a64624e1c46dc54f5b86929ef2`.
- EVM: `f897da548b851541f88cbafc635980a4abcb5f1e5e51b5d3e2675940b4559d1d`.

Implementation commits are `4c63ff60842107445797c1d7beff09ad85798ac4`, `e72769f449136e641f3fb839f741b83ad2c03d6b`, `4f4716d23817cf9475707bb615e0bf6701ef4e4c`, `e6288b98800b885ff8919ba7c0fc14d896a60baf`, `aacbde2d79fa74fce96f6b71ffb24d0921c7b326`, `968dddfdc77e44e8006e838cea5bed7e606d90a8`, and `c36e90958fb3072aebaa89f65517340e3ad51bbc`. The validation baseline is `7f4b2e88bbbdfaf01be5356ff05d40d00fb3d5af`. Validation fixes are `7c8d6c21d2af037bca1b4f2bd5a57caadf4ba40a` (proxy policy), `2431e5fc46fcef36303983aecd75e882613e7bb8` (legacy mini-secret), `7a69e4731100069e70cbfd020ad4cd774c308522` (legacy Ledger/EVM), and `8bfc725e3e11500194420894f7d277c833f74fbd` (checked rolling-test index arithmetic).

- `uv run --no-sync ruff check .`: all checks passed.
- `uv run --no-sync ruff format --check .`: 385 files already formatted.
- `cargo fmt --check --all`: passed; only the known vendored nightly-option warnings were printed.

## Frozen real-receipt CLI E2E

The first fresh-chain frozen-EC `btcli wallet migrate --zk --type p384-rolling` attempt reached `Local proving` with `status: running`, but exited through `AssertionError: frozen CLI timed out after 1200 seconds`. It printed nine `socket.send() raised exception.` warnings. The node remained at block three; migration was not accepted and the three rotating transfers, stale-key rejection, and classical EC rejection assertions did not execute. The expected pass marker was absent. The disposable node, runner, CLI, and prover processes were confirmed stopped. This attempt used genesis `0x2192978e352a931aea196bc889654033dd26bd09f20fb7ce4b1b21e5c6f32241` and account `5DfhGyQdFobKM8NsWvEeAKk5EQQgYe9AydgJ7rMB6E1EqRzV` on the disposable local chain only.

The second attempt completed proving and accepted migration, but failed the harness commitment assertion because the mini-secret zk path derived its rolling key from the raw mini-secret while saving the migrated PQ seed. Commit `97fba6143eca74fc8531df3bed8513eeb6620522` restores the original mini-secret derivation and adds a unit test for the saved-wallet/proof/commitment consistency. The 26 seed-migration, rolling-wallet, and PQ-EVM tests passed.

The final run on commit `a17aaad9904fee65bcf37e28b01599af0405d769` used one local prover and no other build started by this thread. It accepted the real receipt at block `0xf4bf313153bee38b4f289720f020693b029fc3fb23ba074fa80597e176a7ec4d` and verified index-0 commitment `0x297966e91b30039963183dce1fb739555d4cd8f0c679513ecf739277ed78c28e`. It then exited 1 with the exact failure `AssertionError: committed classical signer was accepted while frozen`: the harness treated a normally returned `submit_call` call as classical authorization without inspecting an inclusion report or dispatch result. This is not evidence that the transaction entered a block. The three rotating transfers and stale-key rejection assertions did not execute. `FROZEN REAL RECEIPT CLI ROLLING E2E PASS` is absent. The disposable node, CLI, runner, and prover processes are stopped.

The authorization investigation in `0811a0c98d7ceffa08ce099cfe609e79f765b847` applies the actual unsigned P-384 migration receipt through Executive, asserts `EcFrozen` is true, and rejects the migrated account's sr25519 transaction at both `validate_transaction` and `apply_extrinsic` with `InvalidTransaction::Call`. It also rejects a committed account's ed25519 transaction at both stages, checks sr25519 rejection persists after unfreeze with `BadSigner`, and verifies balances/nonces remain unchanged. All 34 default pallet tests and all six rolling Executive tests passed; the focused rolling-test Clippy check passed. Production code was not changed. The instrumented E2E retry was changed to query and log `EcFrozen` and the native account commitment at the same head and to require an unsuccessful inclusion outcome. That serial retry timed out after 1,200 seconds in local proving before submission, so its added diagnostics did not execute; no complete frozen real-proof CLI E2E pass exists.

The requested final serial E2E used a 2,700-second proving timeout. Its classical assertion accepts a pool-rejection exception or an inclusion report with `success == False`; any `success == True` fails. Proving completed and migration succeeded at block `0xa6fb1262aea7d79b38e16315b4a3a3d0a6eec5d3b0fb2630e825bbeedff24a66` with index-0 commitment `0x297966e91b30039963183dce1fb739555d4cd8f0c679513ecf739277ed78c28e`. The harness then exited 1 before classical submission at its new diagnostic with the exact failure `TypeError: SubstrateConnection.get_block_hash() missing 1 required positional argument: 'block_id'`. The freeze-at-head query, classical assertion, rotating transfers, and stale-key assertion did not execute. The pass marker is absent. The disposable node, CLI, runner, and prover processes are stopped. No other build or test ran.

Before another proving attempt, the disposable harness passed the required block ID with `get_block_hash(None)`. A non-proof fresh-chain dry-run then exercised the complete post-migration segment: the same-head freeze/commitment assertions, classical rejection (`success: False`, validation error `Call`), three successful rolling transfers, stale-key rejection (`Invalid Transaction: Transaction has a bad signature`), and unchanged final commitment. It exited zero with `FROZEN REAL RECEIPT CLI ROLLING E2E DRY-RUN PASS`. The three commitment transitions were index 0 `0x297966e91b30039963183dce1fb739555d4cd8f0c679513ecf739277ed78c28e` to index 1 `0x187c15a51007f53ed0f40c745b719bc1c88dbae31cb42d4bd2f6f44f54797202`, then index 2 `0xe7ad8ea5d04698f2a3cb3c08d410ece15abb394d5cd1112c96b9a38f95540fa6`, then index 3 `0x19f014aae56f1ffeb0a9682bebf72f4afa836f80f51875869cfa22f9a96ee0ed`. This was a non-proof dry-run, not a real-receipt pass. The disposable node and runner were confirmed stopped.

The single subsequent real-proof run started at 2026-12-06T05:20:10Z on commit `c6120ea4cfc62d3c0d0f00765419a3726cbba3b1`, using one local prover, the same disposable local chain, and the 2,700-second CLI proving timeout. It exited zero and printed `FROZEN REAL RECEIPT CLI ROLLING E2E PASS`. The real unsigned migration was accepted at block `0x4b587f1f50728b3fd597e0680ba78472090fb7e3a2c3124275cb94c17834e498` with `stored_key_verified: true` and index-0 commitment `0x297966e91b30039963183dce1fb739555d4cd8f0c679513ecf739277ed78c28e`. The same-head freeze/commitment assertions passed. Classical submission returned an inclusion report with `success: False` and validation error `Call`. Three rolling transfers succeeded at blocks `0x2901224fb232388b429974097be4b31802055bbdcd67e03570c3d7aca884e772`, `0x01c280a6993cdbebe01d4349f65542615cd9d967c74134943042ea62db98cc7e`, and `0xe148e7ed9e1858d2418451deb10449e88f1ed51ab78dad8ac19030ce123b1424`, advancing through the same index-1, index-2, and index-3 commitments as the dry-run. The stale index-0 key was rejected with `Invalid Transaction: Transaction has a bad signature`, and the final commitment remained at index 3. The disposable node, CLI, runner, and prover processes were confirmed stopped. No second real-proof run was started and no push was made.

The broader non-proving fresh-chain E2E first ran against genesis `0x2192978e352a931aea196bc889654033dd26bd09f20fb7ce4b1b21e5c6f32241`. It successfully completed the commitment migration, exact H160/native mirrors, custom-code-220 classical rejection, rolling PQ EVM transfer, rolling indices 1–5, failed-dispatch rotation, stale-key rejection, failed first ML-DSA reveal persistence, revealed-key signing, and all frozen rolling/reveal/PQ-EVM operations. It then failed in the disposable harness's final nonce assertion with `TypeError: 'coroutine' object is not subscriptable` because it indexed an unawaited `Client.query`; the complete pass marker was absent. The harness-only expression was corrected to `assert (await client.query(("System", "Account"), [mapped_address]))["nonce"] == 4`. The corrected fresh-chain rerun exited zero and emitted `LOCAL ROLLING E2E PASS`, including exact index-2 commitment mirrors and the expected mapped-account nonce after the second PQ EVM call. Existing failures remain visible and are not waived.

## Full Python suite

- `INSTA_UPDATE=no uv run --no-sync pytest -q`: **6,317 passed, 371 skipped, one failed**, 211 warnings in 3,227.34 seconds (53m 47s).
- The only failure was `tests/unit/test_services.py::TestOperations::test_a_spec_is_read_in_time_whole_or_up_to_what_one_may_define[path_parameters_not_declared]`: a spec-loading wall-clock assertion took 5.021 seconds rather than under two seconds on the shared host.
- The exact failing case rerun in isolation passed in 1.91 seconds. No production or test code was changed for this transient timing failure. The full-suite exit is nevertheless recorded as failed, not replaced by the focused pass.

## CI-flag Clippy

- `SKIP_WASM_BUILD=1 cargo clippy --workspace --all-targets -- -D warnings`: exit 101. Four test-only lints in the new `pq_rolling_commitment.rs` were fixed and committed as `28f983101cc47dfeac34dcc0f7b90ab75bb35a1b`; `SKIP_WASM_BUILD=1 cargo clippy -p node-subtensor-runtime --test pq_rolling_commitment -- -D warnings` then passed and all five rolling Executive tests passed.
- The remaining default-Clippy failure is two test-only lints in `runtime/tests/pq_evm_enforcement.rs`: unchecked H160 slicing at line 32 and unchecked recovery-ID/chain-ID arithmetic at lines 126–128. This file is new in this PR, absent from `origin/pq-key-migration`, and has no protected marker. The parent explicitly authorized checked/non-panicking repairs without changing its assertions, inputs, or expected values. Full preflight was stopped at the parent’s final instruction; it was not completed and is not reported green. No lint suppression was used.

## Final serial gate results, 2026-12-06 UTC

These commands ran serially from the repository root on top of `608edab0e`, with no other build or test started by this thread. Each repair has its own new commit; no history was rewritten.

- `SKIP_WASM_BUILD=1 cargo clippy --workspace --all-targets -- -D warnings`: initially failed only on the two lint sites in the new `pq_evm_enforcement.rs`. Commit `18e62a85f7595d136781e0606209ab32a9498f2a` uses checked slicing/arithmetic without changing assertions, inputs, or expected values; the exact gate then passed. The previously reported `sdk/bittensor-core/src/keys/pq_evm.rs` `expect_used` lints were not present in this tree.
- `SKIP_WASM_BUILD=1 cargo clippy --workspace --all-targets --all-features -- -D warnings`: initially failed on unchecked benchmark public-key slicing. Commit `4a4e455296896b6fc6fe65de2ee0793773ebe7c0` propagates `BenchmarkError::Stop`; the exact gate then passed.
- `cargo test -p pallet-pq-keys --all-features`: **55 passed, zero failed**, zero doc tests.
- `cargo test --workspace --all-features -p pallet-pq-keys`: the first attempt failed while compiling the runtime Wasm because the native ECDSA benchmark setup used APIs unavailable under `no_std`. Commit `94553fbf00ab8a30eff9551883e6aa64812d0afb` routes real-receipt/ECDSA benchmarks through module-level `risc0-verifier,std` gating and retains a receipt-independent fallback without the duplicate H160 benchmark. This is necessary because FRAME discards per-function `cfg` when generating benchmark self-tests. No production verification was changed. The exact workspace-form gate then passed: pallet **55 passed**, core **155 passed, three ignored**, runtime lib **259 passed**, rolling Executive **six passed**, PQ EVM enforcement **two passed**, fee baseline **331 passed**, and all other selected targets passed.
- `cargo fmt --check --all`: initially reported formatting in the newly edited nested benchmark/test modules. `cargo fmt --all` was limited to the three task-owned Rust files, its formatting-only diff was inspected, and commit `c2ac9100d31a5330d2670d68b36301520c8161da` records it. The exact format gate then passed. Direct-file rustfmt had skipped nested modules because the workspace `skip_children` default remains true.
- Ruff was not rerun for these Rust/Markdown-only repairs; its earlier check and format-check results remain recorded above. No Python file changed in this gate sequence.

The earlier five seed-test failures under workspace feature unification came from the base mock selecting `Risc0Verifier` when `runtime-benchmarks` unified, causing tests with mock proof strings to return `BadProof`/`InvalidMigrationProof`. This branch already separates ordinary `MockVerifier` tests from the production-verifier benchmark mock, and production continues to use `Risc0Verifier`. The additional unified-workspace issue was host-only ECDSA benchmark setup entering the Wasm build; the native module gating above resolves it without weakening bad-proof rejection. No origin-owned or protected runtime test body was edited.

At final gate-fix tip `c2ac9100d31a5330d2670d68b36301520c8161da`, the final all-feature workspace Clippy rerun passed in 18.14 seconds.

- `cargo test --workspace --all-features`: **passed with exit code 0**. All 107 reported test-result lines were `ok`, totaling **4,650 passed, zero failed, 49 ignored**, including zero-test targets and doc tests. The complete output is retained at `/tmp/pq-workspace-all-features.log`. This run completed the required serial gate sequence; no failures were waived and no snapshot baseline changed.
