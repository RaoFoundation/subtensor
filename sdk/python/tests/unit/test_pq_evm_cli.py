"""PQ EVM client encoding and secret-safe CLI argument tests."""

from __future__ import annotations

import sys

import bittensor_core
from typer.testing import CliRunner

from bittensor.cli.commands.evm import app, pq
from bittensor.pq_evm import (
    compact_length,
    encode_unsigned_extrinsic,
    evm_execution_succeeded,
)
from bittensor.pq_migration import PqMigrationSigner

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


def test_secret_stdin_is_read_without_argv_or_echo(monkeypatch, capsys):
    monkeypatch.setattr(
        sys, "stdin", type("Input", (), {"readline": lambda self: "public-test-only\n"})()
    )
    assert pq._secret(True, "unused") == "public-test-only"
    assert "public-test-only" not in capsys.readouterr().out
