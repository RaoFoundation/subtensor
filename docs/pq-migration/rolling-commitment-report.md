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

| Guest | Image ID |
| --- | --- |
| Mini-secret | `46f41ef9a6d4d26d7351484b7fe10468aab027490cd3cdbe47f8e7237db1a200` |
| Ledger | `1046db446d4ab0730c93757a87b9e5adb32a0a22f6efa082f3b74429e0a09127` |
| EVM | `0d3644b45079827b55297cdf59d5b297efeecd3260240ca74adea37eb91b3095` |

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

Final complete Python unit suite: pending.
Final disposable local-chain E2E: pending.
Final full `scripts/preflight.sh`: pending.

## Weights and deployment gates

Targeted benchmark definitions exist. Provisional weight aliases are not reference measurements: no local constant is claimed as a legitimate measured P-384 weight. CI/reference hardware must measure the added dispatchables and signature/reveal paths, and block-fit/resource limits must be assessed before deployment.

`spec_version` remains 498 pending the separately supplied pq-full integration SHA. No spec bump or PR label was applied.

## Dependency changes

`Cargo.lock` contains the intended P-384/SHA-384 dependency family (`p384`, `ecdsa`, `elliptic-curve`, `rfc6979`, `sha2` and support crates), plus the resolved `hybrid-array` 0.4.10 to 0.4.15 and `typenum` 1.19.0 to 1.20.1 updates. The lockfile diff was reviewed rather than regenerated or cleaned blindly. `sdk/python/uv.lock` is unchanged.

## Release state

This report is an implementation and local-validation record, not deployment approval. Final measured sizes, test totals, local-chain evidence, preflight result, and commit identifiers will be added after validation. No commit or push had been made when this draft was written.
