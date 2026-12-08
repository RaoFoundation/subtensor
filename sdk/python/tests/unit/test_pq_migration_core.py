"""PQ migration binding tests; no network or wallet-file integration required."""

import json
from pathlib import Path

import bittensor_core

MNEMONIC = "bottom drive obey lake curtain smoke basket hold race lonely fit walk"
MINI_SECRET = bytes.fromhex("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
FIXTURE_METADATA = json.loads((Path(__file__).parents[1] / "fixtures" / "golden.json").read_text())


def test_pq_derivation_keyfile_and_bound_address_signer(tmp_path):
    from_mnemonic = bittensor_core.PqMigrationKeypair.from_mnemonic(MNEMONIC)
    direct = bittensor_core.PqMigrationKeypair.from_mini_secret(MINI_SECRET)
    assert from_mnemonic.public_key == direct.public_key

    path = tmp_path / "pq-migration.keyfile"
    address = bytes.fromhex("46ebddef8cd9bb167dc30878d7113b7e168e6f0646beffd77d69d39bad76b47a")
    direct.save(str(path), "correct horse", address)
    loaded, loaded_address = bittensor_core.PqMigrationKeypair.load(
        str(path), "correct horse", address
    )
    assert loaded_address == address
    assert loaded.public_key == direct.public_key

    signer = loaded.signer(address)
    signature = signer.sign(b"call + extensions + implicit" * 20)
    assert len(signature) == 32 + 3309
    assert signature[:32] == address
    assert signer.signature_version == 3


def test_pq_payload_does_not_shorten_large_transactions():
    metadata = bytes.fromhex(FIXTURE_METADATA["metadata"]["v15_hex"].removeprefix("0x"))
    # Strip the golden fixture's legacy framing before RuntimeMetadataPrefixed.
    runtime = bittensor_core.Runtime(metadata[metadata.index(b"meta") :], 1, 1, 42)
    call = b"\x00\x00" + bytes(300)
    payload = runtime.pq_signature_payload(
        call,
        account=bytes([9]) * 32,
        era="00",
        nonce=4,
        tip=0,
        tip_asset_id=None,
        genesis_hash=bytes([8]) * 32,
        era_block_hash=bytes([8]) * 32,
    )
    assert len(payload) > 256
    assert payload.startswith(b"bittensor/pq-keys/account-tx/v2" + bytes([9]) * 32 + call)
    assert payload.endswith(bytes([8]) * 64 + b"\x00")


def test_pq_prover_is_enabled_by_default():
    # Default bittensor-core-py builds include local RISC Zero proving with in-guest PBKDF2.
    for fn in (
        "migrate_proof",
        "prove_mnemonic_migration",
        "prove_ledger_migration",
        "prove_ledger_mnemonic_migration",
        "prove_evm_migration",
        "prove_evm_mnemonic_migration",
        "derive_substrate_suri_address",
        "derive_substrate_suri_pq_seed",
    ):
        assert hasattr(bittensor_core, fn), f"missing bittensor_core.{fn}"
