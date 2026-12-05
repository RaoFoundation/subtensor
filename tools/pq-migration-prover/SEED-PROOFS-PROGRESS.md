# Seed-proof progress

Committed baseline: `5b96c1f15` (runtime `736b980ac`, tooling merge `ee8333a83`).
Shared statement 5/5, Python migration 6/6, pallet mock-verifier 24/24, core 142 passed/2 ignored; PyO3 lib compiled and its empty test target passed. Ledger execution 9,437,184 cycles/9 segments, EVM 10,551,296/11.
Next: collect the single capped Ledger proof (started with load 46.09/39.26/33.09), record proving/RSS, then prove EVM serially. Tooling tip is superseded by `cff5d980b`.

Checkpoint `69bcf3f00`: merged final tooling `cff5d980b`; normal `--zk` and Ledger proof routing retained, incompatible `--generate-pq --zk` rejected.
14 merged Python migration tests pass; 6 core PQ migration tests pass; Ruff clean. Ledger proof still running; EVM next.

With-keygen Ledger proof: composite 1,158.364 s + succinct 169.106 s = 1,327.470 s; receipt 223,371 B; native verify 15.250 ms; peak RSS 9,632,148 KiB; wall 22:08.32. Execution 8,373,522 user cycles/9 segments. Receipt saved in `/tmp/pq-with-keygen-fixtures`.
Jacob directed removal of in-guest ML-DSA keygen. Repro branch `9566c110d` merged in progress; address-only guest tests 5/5 pass. Next: complete single Docker guest build, update all pins, then final proofs.

Canonical address-only guests (superseded): mini-secret `f4961242…532b01bc`, Ledger `130c4339…cac2ed5e1`, EVM `e33be169…ef4abaa42`. A later independent `verify --all` exposed workspace-dependent symbol metadata: loaded code/data matched but mini-secret bytes and image ID changed. Deterministic RISC-V stripping is now part of the canonical builder; these earlier pins are retained only for diagnosis.

Stripped canonical builds: mini-secret `533b087d…e8c41acc`, Ledger `697decca…5b86929ef2`, EVM `f897da54…b4559d1d`; all three Docker builds succeeded and SDK/runtime/manifest pins were synchronized. Next: independent `verify --all`, pin/core checks, then create the `9566c110d` merge commit before final proofs.
