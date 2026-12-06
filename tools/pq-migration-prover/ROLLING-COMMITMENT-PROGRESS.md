# Rolling commitment progress

- Base: `701e23a63f9ccce853a08fdf38d49a6f1abe9efb` (`pq-seed-proofs`).
- Branch: `pq-rolling-commitment`.
- Authorized destination after a green matrix and local E2E was previously `origin/pq-key-migration`; the final 2026-12-06 instruction is **do not push**. Parent will push. No push has been made.
- No `pq-full` SHA was supplied: `spec_version` remains 498 and new calls/errors are appended.
- Existing protected runtime/regression tests remain unchanged. New tests are in `runtime/tests/pq_rolling_commitment.rs` and `sdk/python/tests/unit/test_rolling_commitment_wallet.py`.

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
- Final complete Python unit suite, disposable local-dev-chain E2E, full preflight, and logical local commits are pending.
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

Serial final checks will be appended below with exact commands and results. No command result is inferred from a compile alone.

