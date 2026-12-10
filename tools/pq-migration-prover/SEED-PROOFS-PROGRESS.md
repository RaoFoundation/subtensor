# Seed-proof progress

Committed baseline: `5b96c1f15` (runtime `736b980ac`, tooling merge `ee8333a83`).
Shared statement 5/5, Python migration 6/6, pallet mock-verifier 24/24, core 142 passed/2 ignored; PyO3 lib compiled and its empty test target passed. Ledger execution 9,437,184 cycles/9 segments, EVM 10,551,296/11.
Next: collect the single capped Ledger proof (started with load 46.09/39.26/33.09), record proving/RSS, then prove EVM serially. Tooling tip is superseded by `cff5d980b`.

Checkpoint `69bcf3f00`: merged final tooling `cff5d980b`; normal `--zk` and Ledger proof routing retained, incompatible `--generate-pq --zk` rejected.
14 merged Python migration tests pass; 6 core PQ migration tests pass; Ruff clean. Ledger proof still running; EVM next.

With-keygen Ledger proof: composite 1,158.364 s + succinct 169.106 s = 1,327.470 s; receipt 223,371 B; native verify 15.250 ms; peak RSS 9,632,148 KiB; wall 22:08.32. Execution 8,373,522 user cycles/9 segments. Receipt was recorded during the historical with-keygen benchmark.
Jacob directed removal of in-guest ML-DSA keygen. Repro branch `9566c110d` merged in progress; address-only guest tests 5/5 pass. Next: complete single Docker guest build, update all pins, then final proofs.

Canonical address-only guests (superseded): earlier mini-secret, Ledger, and EVM IDs are omitted here; see Git history for the obsolete values. A later independent `verify --all` exposed workspace-dependent symbol metadata: loaded code/data matched but mini-secret bytes and image ID changed. Deterministic RISC-V stripping is now part of the canonical builder; these earlier pins are retained only for diagnosis.

Stripped canonical builds: mini-secret `533b087d…e8c41acc`, Ledger `697decca…5b86929ef2`, EVM `f897da54…b4559d1d`; all three Docker builds succeeded and SDK/runtime/manifest pins were synchronized. Next: independent `verify --all`, pin/core checks, then create the `9566c110d` merge commit before final proofs.

Merge `371f30a99` has parents `69bcf3f00` and `9566c110d`; clean `verify --all` reproduces all three stripped ELFs byte-for-byte, pin checks pass, and core passes 145/146 (1 ignored). Final Ledger proving started serially under the 24,000,000,000-byte cap; EVM and mini-secret follow.

Final stripped Ledger: 2,286,882 user cycles/3 segments; composite 253.011818 s + succinct 49.525081 s = 302.536899 s; wall 5:03.00; receipt 223,371 B; native median11 15.068 ms; peak RSS 9,622,556 KiB. Wrong target and wrong PQ hash rejected; final fixtures replaced the with-keygen copy. Next: Ledger Wasmtime check, then EVM proof serially.

Final stripped EVM: 2,961,476 user cycles/4 segments; composite 239.429768 s + succinct 52.690253 s = 292.120021 s; wall 4:52.67; receipt 223,347 B; native median11 15.061 ms; peak RSS 9,621,484 KiB. Wrong target and wrong PQ hash rejected; Wasmtime median11 27.095 ms with the exact production verifier. Next: real-receipt pallet/runtime tests, then mini-secret proving and local-chain E2E.

Base `4b7ae424b`: final mini-secret receipt generated through real `btcli wallet migrate --zk`; local prover 88.461160 s, CLI wall 99.099 s, outer peak RSS 9,695,364 KiB, receipt 223,371 B. Unsigned zero-fee local migration succeeded and stored key matched byte-for-byte; status and duplicate refusal pass without reproving.
Fresh-receipt and committed-fixture pallet tests both pass, including tampering/wrong-genesis rejection; canonical image `533b087d…e8c41acc`, Wasmtime median11 30.653 ms. Wrong-address CLI refusal now verified for both seed kinds using an unlocked local wallet.

Base `b7ddd9e7f`: mini-secret optimized native median11 15.012 ms; real Ledger `btcli wallet migrate --ledger` succeeded unsigned with zero fee in 314.459 s, with stored-key and encrypted-wallet byte equality.
Ledger `pq-status` and duplicate refusal passed without reproving; EVM CLI E2E completed serially. Next: finish E2E documentation, then merge `pq-evm-enforcement` `e6f056165` and route seed migration through `do_bind_h160`.

Checkpoint `caaa7ceee`: merged core (149 passed/1 ignored + 8 feature tests), real-receipt pallet (32 passed), Executive (4/4), Python (15/15), SDK/docs/format checks all pass. Enforcement E2E passed 383.32 s with mirrored binding, refusals 220/221 and PQ calls while frozen.
Fresh-chain EVM seed migration is active with exact H160/native mirror and encrypted/stored key equality; wrong-address/duplicate refusals pass. Guest pins `533b087d`/`697decca`/`f897da54` verify and the obsolete ID is absent. Next: record this checkpoint and stop the disposable chain.
