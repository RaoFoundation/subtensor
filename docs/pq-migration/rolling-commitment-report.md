---
title: Rolling commitment implementation report
description: Implementation scope, receipt generation, validation status, and remaining deployment gates for algorithm-tagged PQ commitments.
---

# Rolling commitment implementation report

## Scope

Branch: `pq-rolling-commitment`, based on `701e23a63f9ccce853a08fdf38d49a6f1abe9efb`.
Date: 2026-12-05 through 2026-12-06 UTC. No public-network transaction, remote prover, deployment, PR modification, or pq-full merge was used.

Implemented:

- `KeyCommitment { alg: KeyAlg, hash: H256 }` using the specified domain-separated Blake2-256 hash.
- Appended migration/binding calls and errors, retaining the original call/error indices. Legacy calls accept both raw-public-key and tagged ML-DSA journals and keep their immediate-reveal behavior.
- Deterministic P-384 key derivation, bounded index recovery, full-payload RFC6979/low-S signing, and exact commitment matching.
- First-use ML-DSA reveal into the original binding maps.
- Authenticated rolling and reveal transitions outside inner-dispatch rollback, including after failed dispatch.
- Rolling transaction-pool successor tags. A rolling transaction provides its next-commitment tag but does not require a tag for its own current commitment; ordinary account-nonce tags provide sequencing without making the first rolling transaction wait for a nonexistent predecessor.
- Native/H160 binding mirrors, PQ EVM calls, and classical-authorization rejection for both committed and revealed H160 accounts.
- Rust, PyO3, and Python wallet support; generic signing refresh; `btcli --type p384-rolling`; status algorithm/index output; EVM commitment binding; error descriptions.
- Targeted pallet benchmarks and a new production-Executive test file. No existing runtime test file or fee/gas baseline was modified.

The protocol deliberately does **not** add a commitment-possession proof. Legacy EC/zk account-owner authorization is sufficient to select a successor commitment; the migration proof does not establish PQ-key possession or seed recoverability.

## Guest and receipt record

All three Docker guest ELFs were rebuilt reproducibly and their pins checked on 2026-12-05 UTC:

| Guest | Current image ID | Retained legacy image ID |
| --- | --- | --- |
| Mini-secret | `46f41ef9a6d4d26d7351484b7fe10468aab027490cd3cdbe47f8e7237db1a200` | `533b087dc6ce9343d211623eb9e0bc82a330791479f1fdd321df19b2e8c41acc` |
| Ledger | `1046db446d4ab0730c93757a87b9e5adb32a0a22f6efa082f3b74429e0a09127` | `697decca6b933c3fa0b633c45af40bde6a8c20a64624e1c46dc54f5b86929ef2` |
| EVM | `0d3644b45079827b55297cdf59d5b297efeecd3260240ca74adea37eb91b3095` | `f897da548b851541f88cbafc635980a4abcb5f1e5e51b5d3e2675940b4559d1d` |

The rebuilt image IDs are the pinned current guests. Legacy IDs remain only on the matching statement's compatibility path; they do not authorize cross-statement receipts. Canonical mini-secret, Ledger, and EVM receipt/journal fixtures retain their original raw-public-key bytes. Tagged journals and receipts use explicit `commitment` filenames. This preserves the unchanged protected Executive tests while exercising both wire formats.

Real receipts were generated locally, sequentially, without a remote prover. The mini-secret, Ledger, and rolling receipts are each 223,371 bytes; the EVM receipt is 223,347 bytes.

| Statement | Local proof time | Status |
| --- | ---: | --- |
| Rolling P-384 mini-secret | 70.971 s | Runtime verification and tamper rejection passed |
| ML-DSA mini-secret | 266.232 s | Runtime verification and tamper rejection passed |
| ML-DSA Ledger | 508.761 s | Runtime verification, wrong-genesis rejection, and cross-image rejection passed |
| ML-DSA EVM | 616.383 s | Runtime verification, wrong-genesis rejection, and cross-image rejection passed |

## Encoded sizes

The core test uses a `System.remark` call containing 300 bytes and compares complete, length-prefixed signed extrinsics. The final `--nocapture` run measured: P-384 rolling **522 bytes**, sr25519 **409 bytes**, bound ML-DSA **3,720 bytes**, and first-use ML-DSA reveal **5,642 bytes**. The P-384 signature-and-variant delta over sr25519 is **113 bytes**: `(1 + 49 + 96 + 32) - (1 + 64)`.

An ML-DSA reveal contains the linked account (32), a 1,952-byte public key with a two-byte compact length, and a 3,309-byte signature with a two-byte compact length: 5,297 bytes before the signature variant.

## Validation

Rust, receipt, and focused Python checks passed on 2026-12-05 UTC:

- Core suite: 152 passed, one GPU test ignored.
- Ordinary pallet suite: 34 passed.
- Receipt-backed pallet benchmarks with `runtime-benchmarks,risc0-verifier`: 16 passed.
- Production Executive rolling/reveal/H160 suite: **five** tests passed in the final pool-readiness run.
- Earlier focused Python rolling-wallet, EVM CLI, and announced-execution suite: 54 passed; the final offline/PQ/EVM routing subset passed 27 tests, and the hashed-account signing subset passed 226 tests.
- Four exact real-receipt runtime verifier/tamper tests passed.
- Ruff check and format check passed, and generated-docs drift checks passed.
- `cargo fmt --check --all` and `git diff --check` passed.
- All guest reproducibility and pin checks passed.

The initial complete Python unit run found two regressions: raw offline hashed-account preparation had been exempted from its intended early synchronization rejection by numeric wire-type exemptions, and the ordinary native wheel exported the opt-in RISC Zero prover. The transport now identifies authenticated PQ migration using a private signer-path selector instead of exempting wire types 4 and 5 unconditionally; `bittensor-core-py` defaults to `ledger` only, leaving `pq-prover` opt-in. Both existing tests pass after those production fixes. The final full-suite and local-chain results are recorded below.

Additional local-integration corrections and coverage:

- The first rolling transaction no longer carries an unsatisfiable current-commitment `requires` tag. Five Executive tests cover chained rotations, stale keys, failed-dispatch rotation and reveal, committed/revealed H160 rejection, and rolling PQ EVM execution with both mirrors and the two Frontier/extrinsic nonce increments.
- Repeated rolling authority recovery retains the seed-bearing signer instead of querying seed state on a rolling-only signer.
- PQ EVM submission clears the cached signed-extrinsic nonce after inclusion so later calls re-read `account_nextIndex` after Frontier's additional EVM nonce increment.
- Node-built SDK bindings and generated error documentation were regenerated and their drift/name checks passed.
- `spec_version`, existing protected runtime tests, and fee/gas baselines were not changed.

Final serial validation on the committed implementation found and fixed three compatibility issues:

- All five new commitment calls are classified as `ColdkeySwapCalls`, matching the existing PQ account-takeover proxy restrictions. Runtime proxy policy tests now pass.
- Legacy mini-secret raw-public-key receipts use the original mini-secret image ID; the tagged receipt uses the rebuilt image ID.
- The same separation preserves Ledger and EVM receipts, with statement-scoped legacy image IDs and exact original fixture bytes.

The subsequent complete runtime suite passed **731 tests, ignored one, and failed none** across 25 test targets, using `INSTA_UPDATE=no`. This includes 254 runtime-library tests, 331 fee-baseline tests, three protected legacy mini-secret tests, two protected Ledger/EVM Executive tests, five new rolling-commitment Executive tests, and two PQ EVM enforcement tests. The default PQ pallet suite passed **34 tests**; the all-feature suite passed **55 tests**, including legacy/tagged real receipts and benchmark self-tests. Workspace/runtime, runtime Wasm, runtime-benchmarks, and try-runtime compilation checks passed. `bittensor-core` default tests passed 152 with one ignored; all-features passed 155 with three opt-in local CPU proof tests ignored, plus six password-environment and two strict-verification tests in each configuration. Guest pin checks passed for all current guests.

The implementation and validation-fix commits are:

1. `4c63ff60842107445797c1d7beff09ad85798ac4` — algorithm-tagged commitments and rolling authorization.
2. `e72769f449136e641f3fb839f741b83ad2c03d6b` — persistent authorization transitions.
3. `4f4716d23817cf9475707bb615e0bf6701ef4e4c` — rebuilt guests and tagged receipts.
4. `e6288b98800b885ff8919ba7c0fc14d896a60baf` — explicitly provisional weights.
5. `aacbde2d79fa74fce96f6b71ffb24d0921c7b326` — Rust/Python rolling wallets.
6. `968dddfdc77e44e8006e838cea5bed7e606d90a8` — generated bindings and documentation.
7. `c36e90958fb3072aebaa89f65517340e3ad51bbc` — rolling and real-receipt coverage.
8. `7f4b2e88bbbdfaf01be5356ff05d40d00fb3d5af` — validation baseline.
9. `7c8d6c21d2af037bca1b4f2bd5a57caadf4ba40a` — commitment-call proxy policy.
10. `2431e5fc46fcef36303983aecd75e882613e7bb8` — legacy mini-secret receipt compatibility.
11. `7a69e4731100069e70cbfd020ad4cd774c308522` — legacy Ledger/EVM receipt compatibility.
12. `8bfc725e3e11500194420894f7d277c833f74fbd` — checked rolling-test index arithmetic.
13. `28f983101cc47dfeac34dcc0f7b90ab75bb35a1b` — rolling Executive test lint fixes.

Default workspace Clippy found four test-only lints in the new rolling Executive test; its focused `-D warnings` check and all five behavior tests pass after those fixes. Two lints remain in the existing protected `runtime/tests/pq_evm_enforcement.rs`: unchecked H160 slicing and unchecked recovery-ID/chain-ID arithmetic. The protected test is byte-identical to base and was not edited without explicit human approval. Consequently, complete default/all-features Clippy and full preflight are not green.

The frozen-EC real-proof `btcli wallet migrate --zk --type p384-rolling` E2E reached `Local proving` but timed out after 1,200 seconds with `AssertionError: frozen CLI timed out after 1200 seconds`. Nine `socket.send() raised exception.` warnings appeared; the disposable node remained at block three. Migration acceptance and all subsequent transfer/rejection assertions did not run, and the pass marker was absent. The node, CLI, runner, and prover processes were confirmed stopped. No frozen real-proof CLI E2E pass exists.

The broader non-proving fresh-chain E2E first completed all intended on-chain operations through frozen rolling, revealed ML-DSA, and PQ EVM transfers. It then failed in the disposable harness's final nonce assertion with `TypeError: 'coroutine' object is not subscriptable` because it indexed an unawaited `Client.query`; the complete pass marker was absent. The harness-only expression was corrected to `assert (await client.query(("System", "Account"), [mapped_address]))["nonce"] == 4`. The corrected fresh-chain rerun exited zero and emitted `LOCAL ROLLING E2E PASS`, including exact index-2 commitment mirrors and the expected mapped-account nonce after the second PQ EVM call. Full `scripts/preflight.sh` results are recorded below after completion.

The complete Python suite ran **6,317 passed, 371 skipped, one failed** in 53m47s. The single failure was an unrelated two-second wall-clock spec-loading assertion that took 5.021 seconds on the shared host. Its exact isolated rerun passed in 1.91 seconds; no production or test change was made for this timing result, and the complete-suite run remains recorded as failed.

## Weights and deployment gates

Targeted benchmark definitions exist. Provisional weight aliases are not reference measurements: no local constant is claimed as a legitimate measured P-384 weight. CI/reference hardware must measure the added dispatchables and signature/reveal paths, and block-fit/resource limits must be assessed before deployment.

`spec_version` remains 498 pending the separately supplied pq-full integration SHA. No spec bump or PR label was applied.

## Dependency changes

`Cargo.lock` contains the intended P-384/SHA-384 dependency family (`p384`, `ecdsa`, `elliptic-curve`, `rfc6979`, `sha2` and support crates), plus the resolved `hybrid-array` 0.4.10 to 0.4.15 and `typenum` 1.19.0 to 1.20.1 updates. The lockfile diff was reviewed rather than regenerated or cleaned blindly. `sdk/python/uv.lock` is unchanged.

## Release state

This report is an implementation and local-validation record, not deployment approval. Measured encoded sizes, completed Rust test totals, and local commits are recorded above. Full Python, local-chain, Clippy, and preflight outcomes are recorded separately below when complete. No push has been made.
