# Seed-proof benchmark protocol

These are local engineering measurements, not reference-hardware runtime weights.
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
seed and SCALE-encoded path, and bind the supplied PQ public key by hash. PQ
seed derivation and ML-DSA key generation happen only on the host. The guests
do **not** establish that the PQ key is recoverable from the phrase. The
with-keygen measurements below are retained as a historical benchmark.

Canonical stripped image IDs are `533b087dc6ce9343d211623eb9e0bc82a330791479f1fdd321df19b2e8c41acc`
(mini-secret), `697decca6b933c3fa0b633c45af40bde6a8c20a64624e1c46dc54f5b86929ef2`
(Ledger), and `f897da548b851541f88cbafc635980a4abcb5f1e5e51b5d3e2675940b4559d1d`
(EVM).

| Statement | Address-only user cycles | Address-only segments | With-keygen user cycles | With-keygen paging cycles | With-keygen reserved cycles | With-keygen total cycles | With-keygen segments |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Ledger Ed25519 BIP32 | 1,665,810 | 2 | 8,373,522 | 541,412 | 522,250 | 9,437,184 | 9 |
| EVM secp256k1 BIP32 | 2,961,476 | 4 | 9,669,543 | 583,015 | 298,738 | 10,551,296 | 11 |

The address-only execution values above are preliminary measurements from the
pre-strip guests; final stripped-guest results will replace them. The
with-keygen timings are from the final serialized execution-only run on the
loaded host.

For both new statements, successful execution was followed by guest panics for a
wrong target and for an unrelated PQ public key hash. These executions produce no
receipt. Native prover entry points also reject an address mismatch before
loading the guest.

Release proving, receipt size, native verification and new Wasm verification
measurements will be filled from the serialized capped runs below.

Historical mini-secret baseline, for comparison rather than a contemporaneous
remeasurement: 748,665 user cycles; 81.854 s composite plus succinct proving;
223,371-byte receipt; 604,604-byte historical no_std Wasm module; 27.095 ms
Wasmtime median of 11; 489.060 ms Wasmi median of 11; 9,602,972 KiB peak RSS
for the successful capped invocation.

The new exact-production-source harness verified that mini-secret receipt in
26.675 ms (Wasmtime median of 11); its module is 623,479 bytes and its input is
223,482 bytes. The small module size difference follows the dependency-minimal
build; the verification routine, receipt and journal are identical to the
pallet's production path.

The runtime weight remains provisional: `58_028_084_000` ref-time, reused from
`migrate_with_proof`. No local measurement is committed as reference weight.
