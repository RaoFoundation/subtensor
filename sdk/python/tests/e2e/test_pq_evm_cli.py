"""PQ EVM CLI against a disposable Alice-root chain built from this checkout."""

from __future__ import annotations

import asyncio
import json
import os
import sys
from pathlib import Path

import bittensor_core
import pytest

import bittensor as bt
from bittensor.pq_migration import PqMigrationSigner
from tests.harness.samples import dev_wallet

ENDPOINT = os.getenv("E2E_WALLET_ENDPOINT")
pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not ENDPOINT, reason="requires a disposable Alice-root chain"),
]

# Public BIP39 test vector, never a user wallet or secret.
MNEMONIC = (
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
)
PASSWORD = "disposable-local-only"


async def _cli(wallet_path, *args, stdin="", ok=True):
    env = dict(os.environ)
    env["BT_WALLET_PASSWORD"] = "must-not-be-read"
    for name in (
        "CONFIG",
        "ADDRESSES_PATH",
        "PROXIES_PATH",
        "MULTISIGS_PATH",
        "MULTISIG_CACHE",
        "SUBNET_NAMES_CACHE",
        "TOKEN_SYMBOLS_CACHE",
        "PROTECTED_PATH",
        "PROXY_ANNOUNCEMENTS_PATH",
    ):
        env[f"BTCLI_{name}"] = str(wallet_path / f"{name.lower()}.json")
    process = await asyncio.create_subprocess_exec(
        sys.executable,
        "-m",
        "bittensor.cli.main",
        "--yes",
        "--json",
        "--no-mev-shield",
        "--network",
        ENDPOINT,
        "--fallback-endpoints",
        "none",
        "--archive-endpoints",
        "none",
        "--wallet-path",
        str(wallet_path / "wallets"),
        *args,
        env=env,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    stdout, stderr = await asyncio.wait_for(process.communicate(stdin.encode()), 180)
    transcript = (
        f"$ btcli {' '.join(args)}\n"
        f"secret input: stdin (redacted)\n"
        f"{stdout.decode()}{stderr.decode()}"
    )
    if location := os.getenv("E2E_EVIDENCE_DIR"):
        with (Path(location) / "pq-evm-e2e-output.txt").open("a") as output:
            output.write(transcript)
    if ok and process.returncode:
        raise AssertionError(stdout.decode() + stderr.decode())
    decoder, values, remaining = json.JSONDecoder(), [], stdout.decode().strip()
    while remaining:
        value, end = decoder.raw_decode(remaining)
        values.append(value)
        remaining = remaining[end:].strip()
    return values[-1] if values else None


async def test_pq_evm_bind_transfer_call_and_pq_sudo_freeze(tmp_path):
    alice = bt.Wallet("alice", path=str(tmp_path / "wallets"))
    alice._set_coldkey(
        bt.Keypair.create_from_uri("//Alice"),
        encrypt=False,
        overwrite=True,
        save_coldkey_to_env=False,
        coldkey_password=None,
    )
    migrated = await _cli(
        tmp_path,
        "--wallet",
        "alice",
        "wallet",
        "migrate",
        "--pq-wallet-name",
        "alice-pq",
        "--no-prompt",
    )
    assert migrated["bound"] is True

    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        genesis = bytes.fromhex(
            (await client._substrate.raw.genesis_hash()).removeprefix("0x")
        )
        derived = bittensor_core.evm_bind_from_mnemonic(MNEMONIC, genesis)
        mapped = bt.Keypair.create_from_seed(derived["mapped_account"]).ss58_address
        result = await client.execute(
            bt.intents.Transfer(mapped, 20), dev_wallet(), shielded=False
        )
        assert result.success, result.to_dict()

    bound = await _cli(
        tmp_path,
        "evm",
        "bind",
        "--pq-wallet.name",
        "pq_evm",
        "--mnemonic-stdin",
        "--pq-wallet-password-stdin",
        stdin=f"{MNEMONIC}\n{PASSWORD}\n{PASSWORD}\n",
    )
    assert bound["verified"] is True
    status = await _cli(tmp_path, "evm", "pq-status", "--address", bound["address"])
    assert status["binding"]["pq_key"] == status["mirrored"]["pq_key"]

    destination = bt.Keypair.create_from_uri("//Eve").ss58_address
    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        before = int((await client.query(bt.storage.System.Account, [destination]))["data"]["free"])
        transferred = await _cli(
            tmp_path,
            "evm",
            "transfer",
            "--pq-wallet.name",
            "pq_evm",
            "--dest",
            destination,
            "--amount",
            "1",
            "--pq-wallet-password-stdin",
            stdin=PASSWORD + "\n",
        )
        assert transferred["success"] is True
        after = int((await client.query(bt.storage.System.Account, [destination]))["data"]["free"])
        assert after - before == 1_000_000_000

        called = await _cli(
            tmp_path,
            "evm",
            "call",
            "--pq-wallet.name",
            "pq_evm",
            "--target",
            "0x0000000000000000000000000000000000000042",
            "--data",
            "0x",
            "--value",
            "1",
            "--pq-wallet-password-stdin",
            stdin=PASSWORD + "\n",
        )
        assert called["success"] is True

        signer = PqMigrationSigner(
            bt.Wallet("alice-pq", path=str(tmp_path / "wallets")), password=PASSWORD
        )
        try:
            for frozen in (True, False):
                inner = bt.calls.PqKeys.set_ec_frozen(frozen=frozen)
                result = await client.submit_call(
                    bt.calls.Sudo.sudo(call=await client.compose(inner)),
                    signer,
                    shielded=False,
                    wait_for_finalization=True,
                )
                assert result.success, result.to_dict()
                assert await client.query(bt.storage.PqKeys.EcFrozen) is frozen
                evidence = Path(os.environ["E2E_EVIDENCE_DIR"]) / "pq-evm-e2e-output.txt"
                with evidence.open("a") as output:
                    output.write(
                        f"$ PQ-signed //Alice sudo(PqKeys.set_ec_frozen({str(frozen).lower()}))\n"
                        + json.dumps({"success": result.success, "ec_frozen": frozen})
                        + "\n"
                    )
        finally:
            if await client.query(bt.storage.PqKeys.EcFrozen):
                inner = bt.calls.PqKeys.set_ec_frozen(frozen=False)
                result = await client.submit_call(
                    bt.calls.Sudo.sudo(call=await client.compose(inner)),
                    signer,
                    shielded=False,
                    wait_for_finalization=True,
                )
                assert result.success, result.to_dict()
