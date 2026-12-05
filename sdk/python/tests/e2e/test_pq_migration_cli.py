"""PQ migration CLI on a disposable local Alice-root chain."""

from __future__ import annotations

import asyncio
import json
import os
import re
import sys
from pathlib import Path

import pytest

import bittensor as bt
from bittensor.sp_core import Keypair
from tests.harness.samples import dev_wallet

ENDPOINT = os.getenv("E2E_WALLET_ENDPOINT")
pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not ENDPOINT, reason="requires a disposable Alice-root chain"),
]


def redact(text):
    return re.sub(r"(--(?:seed|mnemonic|private-key)) ([^\s]+)", r"\1 <redacted>", text)


class MigrationCLI:
    def __init__(self, directory):
        self.directory = directory
        self.path = str(directory / "wallets")
        self.evidence = []
        self.evidence_dir = None
        self.append_evidence = False
        self.evidence_heading = None
        self.env = dict(os.environ)
        self.env["BT_WALLET_PASSWORD"] = "disposable-local-password"
        for setting in (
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
            self.env[f"BTCLI_{setting}"] = str(directory / f"{setting.lower()}.json")

    def save_evidence(self):
        if self.evidence_dir is not None:
            self.write_evidence(
                self.evidence_dir,
                append=self.append_evidence,
                heading=self.evidence_heading,
            )
            self.append_evidence = False
            self.evidence_heading = None

    async def cli(self, wallet, *args, ok=True):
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
            self.path,
            "--wallet",
            wallet,
            *args,
            env=self.env,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
        out, err = await asyncio.wait_for(process.communicate(), 150)
        self.evidence.append(
            {
                "wallet": wallet,
                "args": args,
                "code": process.returncode,
                "stdout": redact(out.decode()),
                "stderr": redact(err.decode()),
            }
        )
        if ok and process.returncode != 0:
            self.save_evidence()
            assert process.returncode == 0, out.decode() + err.decode()
        decoder, results, remaining = json.JSONDecoder(), [], out.decode().strip()
        self.save_evidence()
        while remaining:
            value, end = decoder.raw_decode(remaining)
            results.append(value)
            remaining = remaining[end:].strip()
        return results[-1] if results else None

    def write_evidence(self, location, append=False, heading=None):
        evidence = []
        for entry in self.evidence:
            args = " ".join(entry["args"])
            if "--mnemonic" in args or "--seed" in args or "--private-key" in args:
                args = "<local coldkey regeneration (secret input redacted)>"
            evidence.append(
                f"$ btcli --wallet {entry['wallet']} "
                + args
                + "\n"
                + entry["stdout"]
                + entry["stderr"]
            )
        evidence_path = Path(location) / "pq-evidence.json"
        if append and evidence_path.exists():
            self.evidence = json.loads(evidence_path.read_text()) + self.evidence
        evidence_path.write_text(json.dumps(self.evidence, indent=2))
        transcript_path = Path(location) / "pq-btcli-e2e-output.txt"
        prefix = transcript_path.read_text().rstrip() + "\n\n" if append else ""
        if heading:
            prefix += f"=== {heading} ===\n\n"
        transcript_path.write_text(prefix + "\n".join(evidence) + "\n")

    async def create(self, name):
        # Use the low-level wallet API here so its generated mnemonic is never
        # emitted by the interactive CLI into evidence or tool logs.
        process = await asyncio.create_subprocess_exec(
            sys.executable,
            "-c",
            "import bittensor as bt, sys; "
            "bt.Wallet(sys.argv[1], path=sys.argv[2]).create_new_coldkey("
            "use_password=False, suppress=True)",
            name,
            self.path,
            env=self.env,
        )
        await process.communicate()
        assert process.returncode == 0
        self.evidence.append(
            {
                "wallet": name,
                "args": ("wallet", "create", "--no-password"),
                "code": process.returncode,
                "stdout": "Local wallet created (mnemonic not displayed).\n",
                "stderr": "",
            }
        )
        return bt.Wallet(name, path=self.path).coldkey


async def free_balance(client, address):
    account = await client.query(bt.storage.System.Account, [address])
    return int(account["data"]["free"]) if account else 0


async def test_pq_migration_cli_mnemonic_transfer_and_refusals(tmp_path):
    run = MigrationCLI(tmp_path)
    source = await run.create("source")
    recipient = await run.create("recipient")
    status = await run.cli("source", "wallet", "pq-status")
    assert status["bound"] is False and status["ec_frozen"] is False

    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        for address in (source.ss58_address,):
            result = await client.execute(
                bt.intents.Transfer(address, 20), dev_wallet(), shielded=False
            )
            assert result.success, result.to_dict()
        migrated = await run.cli(
            "source", "wallet", "migrate", "--pq-wallet-name", "pq", "--no-prompt"
        )
        assert migrated["bound"] is True
        status = await run.cli("pq", "wallet", "pq-status")
        assert status["local_wallet_match"] is True
        assert status["pq_fingerprint"] == migrated["pq_fingerprint"]
        rejected = await run.cli(
            "source",
            "wallet",
            "transfer",
            "--dest",
            recipient.ss58_address,
            "--amount",
            "1",
            ok=False,
        )
        assert rejected["success"] is False
        before = await free_balance(client, recipient.ss58_address)
        transferred = await run.cli(
            "pq", "wallet", "transfer", "--dest", recipient.ss58_address, "--amount", "1"
        )
        assert transferred["success"] is True
        assert await free_balance(client, recipient.ss58_address) > before
        await run.cli(
            "source",
            "wallet",
            "regen-coldkey",
            "--seed",
            os.urandom(32).hex(),
            "--no-password",
            "--overwrite",
        )
        raw_address = bt.Wallet("source", path=run.path).coldkeypub.ss58_address
        result = await client.execute(
            bt.intents.Transfer(raw_address, 20), dev_wallet(), shielded=False
        )
        assert result.success, result.to_dict()
        await run.cli("source", "wallet", "migrate", "--pq-wallet-name", "raw-pq")
        # A derivation path must not silently become its base mini secret.
        derived = bt.Wallet("source", path=run.path)
        derived._set_coldkey(
            Keypair.create_from_uri("//Alice"),
            encrypt=False,
            overwrite=True,
            save_coldkey_to_env=False,
            coldkey_password=None,
        )
        run.evidence.append(
            {
                "wallet": "source",
                "args": ("<local derived-key wallet setup>",),
                "code": 0,
                "stdout": "Local derived-key wallet prepared (secret not displayed).\n",
                "stderr": "",
            }
        )
        await run.cli("source", "wallet", "migrate", "--pq-wallet-name", "derived-pq", ok=False)
        stub = await run.cli(
            "source", "wallet", "migrate", "--pq-wallet-name", "stub", "--zk", ok=False
        )
        assert stub is None or not stub.get("success", False)
        if location := os.getenv("E2E_EVIDENCE_DIR"):
            run.write_evidence(location)


async def test_pq_migration_cli_ec_freeze_and_unfreeze(tmp_path):
    run = MigrationCLI(tmp_path)
    if location := os.getenv("E2E_EVIDENCE_DIR"):
        run.evidence_dir = location
        run.append_evidence = True
        run.evidence_heading = "EC freeze / unfreeze scenario"
    source = await run.create("pq")
    await run.create("recipient")
    recipient = bt.Wallet("recipient", path=run.path).coldkeypub.ss58_address
    await run.create("unbound")
    unbound = bt.Wallet("unbound", path=run.path).coldkeypub.ss58_address

    async def set_frozen(client, frozen):
        return await run.cli("alice-pq", "wallet", "set-ec-frozen", "--frozen", str(frozen).lower())

    alice = bt.Wallet("alice", path=run.path)
    alice._set_coldkey(
        Keypair.create_from_uri("//Alice"),
        encrypt=False,
        overwrite=True,
        save_coldkey_to_env=False,
        coldkey_password=None,
    )
    run.evidence.append(
        {
            "wallet": "alice",
            "args": ("<local Alice derived-key wallet setup>",),
            "code": 0,
            "stdout": "Local Alice wallet prepared (secret not displayed).\n",
            "stderr": "",
        }
    )

    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        assert await client.query(bt.storage.Sudo.Key) == alice.coldkeypub.ss58_address
        for address in (source.ss58_address, unbound):
            result = await client.execute(
                bt.intents.Transfer(address, 20), dev_wallet(), shielded=False
            )
            assert result.success, result.to_dict()
        migrated = await run.cli(
            "alice",
            "wallet",
            "migrate",
            "--pq-wallet-name",
            "alice-pq",
            "--generate-pq",
            "--no-prompt",
        )
        assert migrated["bound"] is True and "independent" in migrated["warning"]
        migrated = await run.cli(
            "pq", "wallet", "migrate", "--pq-wallet-name", "pq-linked", "--no-prompt"
        )
        assert migrated["bound"] is True
        await set_frozen(client, True)
        try:
            status = await run.cli("pq", "wallet", "pq-status")
            assert status["ec_frozen"] is True and status["bound"] is True
            before = await free_balance(client, recipient)
            transferred = await run.cli(
                "pq-linked", "wallet", "transfer", "--dest", recipient, "--amount", "1"
            )
            assert transferred["success"] is True
            assert await free_balance(client, recipient) > before
            rejected = await run.cli(
                "unbound", "wallet", "transfer", "--dest", recipient, "--amount", "1", ok=False
            )
            assert rejected["success"] is False
            frozen_migration = await run.cli(
                "unbound", "wallet", "migrate", "--pq-wallet-name", "frozen-pq", ok=False
            )
            assert frozen_migration is None or "EC binding is frozen" in json.dumps(
                frozen_migration
            )
        finally:
            await set_frozen(client, False)
        status = await run.cli("unbound", "wallet", "pq-status")
        assert status["ec_frozen"] is False and status["bound"] is False
        before = await free_balance(client, recipient)
        transferred = await run.cli(
            "unbound", "wallet", "transfer", "--dest", recipient, "--amount", "1"
        )
        assert transferred["success"] is True
        assert await free_balance(client, recipient) > before

    run.save_evidence()
