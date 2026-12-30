# Seed-proof benchmark protocol

These are historical RISC Zero 3.1.0 engineering measurements, not
reference-hardware runtime weights. The 3.1.0 proof system is unsound and its
receipts must not be accepted after the 3.2.0 verifier upgrade. Current guest
IDs and hashes are recorded in `guests.toml`.
The two new pallet weight methods deliberately retain the explicitly provisional
mini-secret value until CI performs reference measurements.

## Method

- Guest: RISC Zero 3.1.0, release ELF, one statement per guest.
- Inputs: only the public test mnemonic `abandon ... about`, empty passphrase,
  Ledger `m/44'/354'/0'/0'/0'`, EVM `m/44'/60'/0'/0/0`.
- Execution: `ExecutorImpl`; report user, paging, reserved, total cycles and segments.
- Proving: release composite followed by succinct compression; Borsh receipt size.
- Native verification: median of 11 `Receipt::verify(image_id)` calls.
- Wasm verification: the exact `pallets/pq-keys/src/risc0.rs` source is included by
  the dependency-minimal `no_std` harness; Wasmtime median of 11.
- Proving is serialized and run with `prlimit --as=24000000000` and `/usr/bin/time -v`.
- Machine: 16-core AMD EPYC 9R14, 30 GiB RAM plus swap. This is a shared build host.
  Record load immediately before each proving run; timings are not idle-machine claims.

## Results

The canonical seed guests derive the classical address from the private BIP-39
seed and packed little-endian `u32` path bytes (4 bytes per component; host
PQ-seed derivation separately uses `scale_path`), and bind the supplied PQ
public key via its algorithm-tagged commitment hash. PQ seed derivation and
ML-DSA key generation happen only on the host. The guests do **not** establish
that the PQ key is recoverable from the phrase. The with-keygen measurements
below are retained as a historical benchmark.

The canonical stripped image IDs at the time of these measurements were
`9f6c612dbd0923a227c3dec53a2bc587f1e1eeadd692736ca0f3919d43772534`
(mini-secret, Sr25519 + Ed25519),
`1046db446d4ab0730c93757a87b9e5adb32a0a22f6efa082f3b74429e0a09127` (Ledger),
and `0d3644b45079827b55297cdf59d5b297efeecd3260240ca74adea37eb91b3095` (EVM).
The historical pre-commitment benchmark runs below measured the legacy image
IDs `533b087dc6ce9343d211623eb9e0bc82a330791479f1fdd321df19b2e8c41acc`
(legacy mini-secret),
`697decca6b933c3fa0b633c45af40bde6a8c20a64624e1c46dc54f5b86929ef2` (legacy
Ledger), and
`f897da548b851541f88cbafc635980a4abcb5f1e5e51b5d3e2675940b4559d1d` (legacy EVM).

| Statement | Address-only user cycles | Address-only segments | With-keygen user cycles | With-keygen paging cycles | With-keygen reserved cycles | With-keygen total cycles | With-keygen segments |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Ledger Ed25519 BIP32 | 2,286,882 | 3 | 8,373,522 | 541,412 | 522,250 | 9,437,184 | 9 |
| EVM secp256k1 BIP32 | 2,961,476 | 4 | 9,669,543 | 583,015 | 298,738 | 10,551,296 | 11 |

The Ledger address-only execution above used 116,712 paging cycles, 217,846
reserved cycles, and 2,621,440 total cycles in 0.076937 s on the final stripped
guest. EVM used 189,123 paging cycles, 126,201 reserved cycles, and 3,276,800
total cycles in 0.106954 s. The with-keygen timings are from the serialized
execution-only run on the loaded host.

For both new statements, successful execution was followed by guest panics for a
wrong target and for an unrelated PQ public key hash. These executions produce no
receipt. Native prover entry points also reject an address mismatch before
loading the guest.

Release proving, receipt size, native verification and new Wasm verification
measurements from the serialized capped runs:

| Statement | Composite (s) | Succinct (s) | Total (s) | Wall | Receipt (B) | Native median 11 (ms) | Wasmtime median 11 (ms) | Wasm module (B) | Peak RSS (KiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Mini-secret CLI | — | — | — | 88.461160 | 223,371 | 15.012 | 30.653 | 623,302 | 9,695,364 |
| Ledger address-only | 253.011818 | 49.525081 | 302.536899 | 5:03.00 | 223,371 | 15.068 | 27.145 | 623,302 | 9,622,556 |
| EVM address-only | 239.429768 | 52.690253 | 292.120021 | 4:52.67 | 223,347 | 15.061 | 27.095 | 623,302 | 9,621,484 |

Both final seed proofs exited successfully. The final mini-secret proof was
produced by the real `btcli wallet migrate --zk` path, not the standalone Rust
fixture generator. Its 88.461160 s is the total local prover wall measured by
the CLI instrumentation; composite and succinct subtimings were not collected.
The CLI wall including local-chain interaction was 99.099 s, and the outer
`/usr/bin/time -v` wall was 1:39.71. Load sampled during proving was
11.95/8.03/10.99. Its receipt SHA-256 is
`354b2d8c7cdfb86b442a60899ecf33d834f132508738df0cf79b0f8522ee90c7`.

Wasmtime inputs are 223,482 bytes for mini-secret and Ledger, and 223,446 bytes
for EVM. The exact-production-source harness supplies
only the WASI environment and a read-only C `memcmp`; verification uses the
pallet's `risc0.rs` directly.

Historical mini-secret baseline, for comparison rather than a contemporaneous
remeasurement: 748,665 user cycles; 81.854 s composite plus succinct proving;
223,371-byte receipt; 604,604-byte historical no_std Wasm module; 27.095 ms
Wasmtime median of 11; 489.060 ms Wasmi median of 11; 9,602,972 KiB peak RSS
for the successful capped invocation.

The new exact-production-source harness verified that mini-secret receipt in
26.675 ms (Wasmtime median of 11); its module is 623,479 bytes and its input is
223,482 bytes. The small module size difference follows the dependency-minimal
build; the verification routine, receipt and journal are identical to the
pallet's production path. The final CLI mini-secret receipt supersedes this
historical fixture for the measurements in the table above.

## Local CLI validation

All commands used only the local dev chain at `ws://127.0.0.1:39944`, with no
fallback or archive endpoints.

- Normal `btcli wallet migrate --zk`: unsigned, zero-fee inclusion; stored key
  and encrypted local wallet matched byte-for-byte; status and duplicate
  refusal passed without reproving.
- Ledger `btcli wallet migrate --ledger`: unsigned, zero-fee inclusion in
  314.459 s CLI wall; stored key and encrypted local wallet matched
  byte-for-byte; status and duplicate refusal passed without reproving.
- EVM `btcli evm migrate`: unsigned, zero-fee inclusion in 349.022 s CLI wall;
  stored key and encrypted local wallet matched byte-for-byte; status and
  duplicate refusal passed without reproving. Pre-enforcement status correctly
  reported `evm_enforcement=false` on this chain.
- After the enforcement merge, a fresh local-chain EVM seed migration succeeded;
  `evm pq-status` reported `evm_enforcement=true`, `mirror_matches=true`, and
  exact H160/native key equality. Stored/encrypted key equality, wrong-address
  refusal and duplicate refusal passed. The temporary wrapper timed out at
  600 s under shared host load, but the CLI prover completed and submitted the
  binding; a separate verification run passed without reproving.
- The enforcement CLI E2E passed in 383.32 s: H160 binding and native mirror,
  ECDSA refusal codes 220 and 221, PQ transfers/calls, and PQ `evm_call` while
  frozen all succeeded.
- Wrong Ledger and EVM target addresses were refused after derivation but
  before wallet creation, network submission or proving.

The runtime weight remains provisional: `58_028_084_000` ref-time, reused from
`migrate_with_proof`. No local measurement is committed as reference weight.
