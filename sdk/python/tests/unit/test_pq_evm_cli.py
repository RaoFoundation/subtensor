"""PQ EVM client encoding and secret-safe CLI argument tests."""

from __future__ import annotations

import asyncio
import json
import sys
from types import SimpleNamespace

import bittensor_core
from typer.testing import CliRunner

from bittensor.cli.commands.evm import app, pq
from bittensor.pq_evm import (
    compact_length,
    encode_unsigned_extrinsic,
    evm_execution_succeeded,
)
from bittensor.pq_migration import PqMigrationSigner, unlock_pq_signer
from bittensor.wallet import Wallet

MNEMONIC = (
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
)


def test_mnemonic_address_vectors_and_message():
    expected = [
        "9858effd232b4033e47d90003d41ec34ecaeda94",
        "6fac4d18c912343bf86fa7049364dd4e424ab9c0",
    ]
    for index, address in enumerate(expected):
        derived = bittensor_core.evm_bind_from_mnemonic(
            MNEMONIC, bytes([7]) * 32, bittensor_core.evm_path(index)
        )
        assert derived["h160"].hex() == address
        assert len(derived["mapped_account"]) == 32
        assert len(derived["eth_signature"]) == 65
        assert len(derived["pq_signature"]) == 3309
        message = bittensor_core.evm_bind_message(
            bytes([7]) * 32, derived["h160"], derived["pq_public"]
        )
        assert message.startswith("bittensor/pq-bind-h160\ngenesis: 0x070707")
        assert f"\naddress: 0x{address}\nscheme: ml-dsa-65\npq_key: 0x" in message
        assert not message.endswith("\n")


def test_unsigned_v4_framing():
    assert compact_length(63) == bytes([252])
    assert compact_length(64) == bytes([1, 1])
    assert encode_unsigned_extrinsic(b"\x01\x02") == b"\x0c\x04\x01\x02"


def test_pq_adapter_uses_unshortened_payload():
    signer = PqMigrationSigner.__new__(PqMigrationSigner)
    payloads = []
    signer._unlock = lambda: type(
        "Signer", (), {"sign": lambda self, payload: payloads.append(payload) or b"signature"}
    )()

    class Unsigned:
        call_data = bytes(range(256))
        included_in_extrinsic = b"extensions"
        included_in_signed_data = b"implicit"

    assert signer.sign_unsigned_extrinsic(Unsigned()) == b"signature"
    assert payloads == [Unsigned.call_data + b"extensionsimplicit"]


def test_pq_call_composes_u256_as_little_endian_limbs(monkeypatch):
    calls = []

    class Raw:
        async def compose_call(self, pallet, call, fields):
            calls.append(fields)
            return fields

    client = SimpleNamespace(
        _substrate=SimpleNamespace(raw=Raw()),
        query=lambda *_: None,
    )
    signer = SimpleNamespace(pq_public_key=b"public")
    fields = {"value_wei": 2**64 + 5, "max_fee": 2**192 + 7}

    async def authorized(*args):
        return signer, bytes(32), "0x" + "11" * 20

    async def submitted(*args):
        return SimpleNamespace(success=True, block_hash="0x00")

    monkeypatch.setattr(pq, "_authorized_wallet", authorized)
    monkeypatch.setattr(pq, "submit_pq_call", submitted)
    monkeypatch.setattr(pq, "evm_execution_succeeded", lambda _: True)
    asyncio.run(
        pq._pq_evm_call(
            client,
            SimpleNamespace(dry_run=False),
            "pq",
            bytes(20),
            b"",
            **fields,
            gas_limit=100_000,
            password_stdin=False,
        )
    )
    assert calls[0]["value"] == [5, 1, 0, 0]
    assert calls[0]["max_fee_per_gas"] == [7, 0, 0, 1]


def test_evm_password_never_reads_environment(monkeypatch):
    monkeypatch.setenv("BT_WALLET_PASSWORD", "must-not-be-read")
    monkeypatch.setattr(
        pq.wallets,
        "resolve_wallet_password",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("environment password resolution is forbidden for EVM PQ keys")
        ),
    )
    monkeypatch.setattr(pq, "interactive", lambda _: False)
    try:
        pq._password(type("Context", (), {"wallet_path": "/tmp"})())
    except ValueError as error:
        assert "--pq-wallet-password-stdin" in str(error)
    else:
        raise AssertionError("EVM PQ passwords require stdin or a hidden terminal prompt")


def test_evm_result_requires_successful_execution_event():
    for event_id, expected in [("Executed", True), ("ExecutedFailed", False), ("Other", False)]:
        event = {"event": {"module_id": "EVM", "event_id": event_id}}
        result = type("Result", (), {"events": [event]})()
        assert evm_execution_succeeded(result) is expected


def test_secret_arguments_are_only_stdin_flags():
    result = CliRunner().invoke(app, ["bind", "--help"])
    assert result.exit_code == 0, result.output
    assert "--private-key-stdin" in result.output
    assert "--mnemonic-stdin" in result.output
    assert "--private-key " not in result.output
    assert "--mnemonic " not in result.output
    assert "--passphrase " not in result.output
    for command in ("transfer", "call"):
        result = CliRunner().invoke(app, [command, "--help"])
        assert result.exit_code == 0, result.output
        assert "--private-key" not in result.output
        assert "--mnemonic" not in result.output


def test_bind_persists_new_pq_wallet_once_before_submission(tmp_path, monkeypatch):
    derived = bittensor_core.evm_bind_from_mnemonic(MNEMONIC, bytes([7]) * 32)

    async def genesis(client):
        return bytes([7]) * 32

    async def precheck(*args):
        return None

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(pq, "_bind_precheck", precheck)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: MNEMONIC if args[1] == "BIP39 mnemonic" else "local-test-password",
    )
    saved = []

    async def verify_submission(client, app_ctx, derivation):
        wallet_path = tmp_path / "wallets" / "pq_evm"
        public = json.loads((wallet_path / "coldkeypub.txt").read_text())
        signer = unlock_pq_signer(
            Wallet("pq_evm", path=str(tmp_path / "wallets")), password="local-test-password"
        )
        saved.append(public["h160"])
        assert public["ss58Address"] == pq._mapped_ss58(derived["mapped_account"])
        assert bytes(signer.public_key) == derived["pq_public"]
        return {"verified": True}

    monkeypatch.setattr(pq, "_bind_chain", verify_submission)
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda function: asyncio.run(function(None)),
        output=SimpleNamespace(
            alert=lambda *args: None,
            detail=lambda *args: None,
            error=lambda message: (_ for _ in ()).throw(AssertionError(message)),
            message=lambda *args: None,
        ),
        confirm=lambda *args: True,
    )
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="pq_evm",
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=True,
        passphrase_stdin=False,
        password_stdin=True,
    )


def test_secret_stdin_is_read_without_argv_or_echo(monkeypatch, capsys):
    monkeypatch.setattr(
        sys, "stdin", type("Input", (), {"readline": lambda self: "public-test-only\n"})()
    )
    assert pq._secret(True, "unused") == "public-test-only"
    assert "public-test-only" not in capsys.readouterr().out
