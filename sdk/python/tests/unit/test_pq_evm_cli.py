"""PQ EVM client encoding and secret-safe CLI argument tests."""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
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
from bittensor.sp_core import ss58_encode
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


def test_commitment_binding_uses_tagged_raw_scale_signature():
    private = bytes(
        bittensor_core.evm_private_key_from_mnemonic(MNEMONIC, bittensor_core.EVM_DEFAULT_PATH)
    )
    address = bytes(bittensor_core.evm_h160_from_private_key(private))
    assert address.hex() == "9858effd232b4033e47d90003d41ec34ecaeda94"
    rolling = bittensor_core.P384RollingKeypair.from_pq_seed(bytes([8]) * 32, 0)
    signature = bytes(
        bittensor_core.evm_commitment_signature_from_private_key(
            private, bytes([7]) * 32, address, bytes(rolling.public_key), 0
        )
    )
    assert len(signature) == 65
    assert signature[64] in (0, 1)
    # Verify evm_commitment_bind_message formats the EIP-191 commitment bind statement (#99).
    msg = bytes(
        bittensor_core.evm_commitment_bind_message(
            bytes([7]) * 32, address, 0, bytes(rolling.commitment)
        )
    ).decode("utf-8")
    assert f"\ngenesis: 0x{(bytes([7]) * 32).hex()}\n" in msg
    assert f"\naddress: 0x{address.hex()}\n" in msg
    assert "\nalg: p384-rolling\n" in msg
    assert msg.endswith(f"\ncommitment: 0x{bytes(rolling.commitment).hex()}")


async def test_commitment_binding_verifies_rpc_hex_hashes(monkeypatch):
    rolling = bittensor_core.P384RollingKeypair.from_pq_seed(bytes([8]) * 32, 0)
    h160 = bytes([3]) * 20
    mapped = bytes(bittensor_core.evm_mapped_account(h160))
    expected = {
        "alg": "P384Rolling",
        "hash": "0x" + bytes(rolling.commitment).hex(),
    }
    queried_blocks = []

    class Raw:
        async def compose_call(self, pallet, call, fields):
            assert (pallet, call) == ("PqKeys", "bind_h160_with_commitment")
            assert fields["commitment"]["hash"] == bytes(rolling.commitment)
            return "binding call"

    class Client:
        _substrate = SimpleNamespace(raw=Raw())

        async def query(self, storage, args=None, *, block_hash=None):
            assert storage in (
                ("PqKeys", "PqCommitmentOfH160"),
                ("PqKeys", "PqCommitmentOf"),
                ("PqKeys", "PqCommitmentAccountOfH160"),
                ("PqKeys", "PqCommitmentH160OfAccount"),
            )
            queried_blocks.append(block_hash)
            if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                return pq._mapped_ss58(mapped)
            if storage == ("PqKeys", "PqCommitmentH160OfAccount"):
                return "0x" + h160.hex()
            return expected

    async def submitted(client, call):
        assert call == "binding call"
        return SimpleNamespace(success=True, block_hash="0x00")

    original = pq.submit_unsigned
    pq.submit_unsigned = submitted

    async def precheck(*args):
        return None

    monkeypatch.setattr(pq, "_bind_precheck", precheck)
    try:
        result = await pq._bind_chain(
            Client(),
            SimpleNamespace(dry_run=False),
            {
                "h160": h160,
                "mapped_account": mapped,
                "pq_public": bytes(rolling.public_key),
                "eth_signature": bytes(65),
                "migration_type": "p384-rolling",
            },
        )
    finally:
        pq.submit_unsigned = original
    assert result["verified"]
    assert result["commitment"] == expected["hash"]
    assert "pq_key" not in result
    assert queried_blocks == ["0x00", "0x00", "0x00", "0x00"]


async def test_committed_h160_wallet_refreshes_rolling_state(tmp_path, monkeypatch):
    from bittensor import pq_migration

    h160 = bytes([3]) * 20
    mapped = bytes(bittensor_core.evm_mapped_account(h160))
    wallet = Wallet("pq_evm", path=str(tmp_path))
    public = pq_migration.Keypair(ss58_address=pq._mapped_ss58(mapped))
    wallet._set_coldkeypub(public, overwrite=False)
    key = bittensor_core.PqMigrationKeypair.from_pq_seed(bytes([8]) * 32)
    pq_migration.save_wallet(key, wallet, wallet, "test-password", pq_key_type="p384-rolling")
    metadata_path = Path(wallet.coldkeypub_file.path)
    metadata = json.loads(metadata_path.read_text())
    metadata["h160"] = "0x" + h160.hex()
    metadata_path.write_text(json.dumps(metadata))
    monkeypatch.setattr(
        pq_migration,
        "unlock_pq_signer",
        lambda *args, **kwargs: key.signer(pq_migration.ss58_decode(public.ss58_address)),
    )
    expected = {
        "alg": "P384Rolling",
        "hash": "0x"
        + bytes(
            bittensor_core.P384RollingKeypair.from_pq_seed(bytes([8]) * 32, 2).commitment
        ).hex(),
    }
    queried = []

    async def raw_query(pallet, storage, args):
        assert (pallet, storage) == ("PqKeys", "PqCommitmentOf")
        assert args == [public.ss58_address]
        return expected

    class Client:
        _substrate = SimpleNamespace(raw=SimpleNamespace(query=raw_query))

        async def query(self, storage, args=None):
            queried.append((storage, args))
            if storage in (("PqKeys", "PqCommitmentOfH160"), ("PqKeys", "PqCommitmentOf")):
                return expected
            if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                return public.ss58_address
            if storage == ("PqKeys", "PqCommitmentH160OfAccount"):
                return "0x" + h160.hex()
            raise AssertionError(storage)

    monkeypatch.setattr(pq, "_password", lambda *args, **kwargs: "test-password")
    signer, account, address = await pq._authorized_wallet(
        Client(), SimpleNamespace(wallet_path=str(tmp_path)), "pq_evm", False
    )
    assert signer.cached_index == 2
    assert account == mapped
    assert address == "0x" + h160.hex()
    assert queried == [
        (("PqKeys", "PqCommitmentOfH160"), ["0x" + h160.hex()]),
        (("PqKeys", "PqCommitmentOf"), [pq._mapped_ss58(mapped)]),
        (("PqKeys", "PqCommitmentAccountOfH160"), ["0x" + h160.hex()]),
        (("PqKeys", "PqCommitmentH160OfAccount"), [pq._mapped_ss58(mapped)]),
    ]
    # Generic signing repeats the authority query. The first recovered migration
    # signer must retain its seed rather than expose only a rolling keypair.
    await pq_migration.verify_binding(Client()._substrate.raw, signer)
    signed = signer.sign(b"full local payload")
    assert len(signed) == 49 + 96 + 32
    assert signer.cached_index == 3


def test_unsigned_v4_framing():
    assert compact_length(63) == bytes([252])
    assert compact_length(64) == bytes([1, 1])
    assert encode_unsigned_extrinsic(b"\x01\x02") == b"\x0c\x04\x01\x02"


def test_pq_adapter_uses_unshortened_payload():
    signer = PqMigrationSigner.__new__(PqMigrationSigner)
    signer.ss58_address = ss58_encode(bytes([9]) * 32, 42)
    payloads = []
    signer._unlock = lambda: type(
        "Signer", (), {"sign": lambda self, payload: payloads.append(payload) or b"signature"}
    )()

    class Unsigned:
        public_key = bytes([9]) * 32
        call_data = bytes(range(256))
        included_in_extrinsic = b"extensions"
        included_in_signed_data = b"implicit"

    assert signer.sign_unsigned_extrinsic(Unsigned()) == b"signature"
    assert payloads == [
        b"bittensor/pq-keys/account-tx/v2"
        + bytes([9]) * 32
        + Unsigned.call_data
        + b"extensionsimplicit"
    ]


def test_pq_call_composes_u256_as_little_endian_limbs(monkeypatch):
    calls = []

    class Raw:
        async def compose_call(self, pallet, call, fields):
            calls.append(fields)
            return fields

        def clear_nonce_cache_for_account(self, address):
            calls.append({"nonce_cache_cleared": address})

    client = SimpleNamespace(
        _substrate=SimpleNamespace(raw=Raw()),
        query=lambda *_: None,
    )
    signer = SimpleNamespace(pq_public_key=b"public", ss58_address="mapped")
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
    assert calls[1] == {"nonce_cache_cleared": "mapped"}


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
        migration_type="ml-dsa-65",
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


def test_secret_and_password_reject_eof_and_empty_input(monkeypatch):
    import io

    import pytest

    # EOF must be rejected for secrets, passwords, and even allow_empty passphrases (#45).
    monkeypatch.setattr(sys, "stdin", io.StringIO(""))
    with pytest.raises(ValueError, match="unexpected EOF"):
        pq._secret(True, "PQ keyfile password")
    monkeypatch.setattr(sys, "stdin", io.StringIO(""))
    with pytest.raises(ValueError, match="unexpected EOF"):
        pq._secret(True, "BIP39 passphrase", allow_empty=True)
    monkeypatch.setattr(sys, "stdin", io.StringIO(""))
    with pytest.raises(ValueError, match="unexpected EOF"):
        pq._password(SimpleNamespace(), stdin=True, confirm=True)

    # Explicit empty line is rejected for passwords but allowed for BIP39 passphrase.
    monkeypatch.setattr(sys, "stdin", io.StringIO("\n"))
    with pytest.raises(ValueError, match="cannot be empty"):
        pq._secret(True, "PQ keyfile password")
    monkeypatch.setattr(sys, "stdin", io.StringIO("\n"))
    assert pq._secret(True, "BIP39 passphrase", allow_empty=True) == ""


def test_u256_and_gas_limit_validation_rejects_negative_bool_and_overflow():
    import pytest

    for bad in (-1, 1 << 256, True, False):
        with pytest.raises(ValueError, match="2\\^256"):
            pq._u256_limbs(bad, "value")
    for bad_gas in (-1, 1 << 64, True, False):
        with pytest.raises(ValueError, match="2\\^64"):
            pq._validate_gas_limit(bad_gas)
    assert pq._u256_limbs(0, "value") == [0, 0, 0, 0]
    assert pq._u256_limbs((1 << 256) - 1, "value") == [(1 << 64) - 1] * 4


def test_failed_evm_bind_preserves_preexisting_keyfiles(tmp_path, monkeypatch):
    import pytest
    import typer

    wallet_dir = tmp_path / "wallets" / "pq_evm"
    wallet_dir.mkdir(parents=True)
    secret_path = wallet_dir / "coldkey"
    public_path = wallet_dir / "coldkeypub.txt"
    secret_path.write_bytes(b"pre-existing secret")
    public_path.write_bytes(b'{"ss58Address":"pre-existing"}')

    async def genesis(client):
        return bytes([7]) * 32

    async def precheck(*args):
        return None

    saved = []

    def boom_save(*args, **kwargs):
        saved.append(True)
        raise OSError("disk full")

    async def fail_submit(*args, **kwargs):
        raise ValueError("rpc unavailable")

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(pq, "_bind_precheck", precheck)
    monkeypatch.setattr(pq, "_bind_chain", fail_submit)
    monkeypatch.setattr(pq, "save_wallet", boom_save)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: MNEMONIC if args[1] == "BIP39 mnemonic" else "local-test-password",
    )
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda function: asyncio.run(function(None)),
        output=SimpleNamespace(
            json_mode=False,
            alert=lambda *a, **kw: None,
            detail=lambda *a, **kw: None,
            error=lambda *a, **kw: None,
            message=lambda *a, **kw: None,
        ),
        confirm=lambda *a: True,
    )
    with pytest.raises(typer.Exit):
        pq.bind(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="pq_evm",
            migration_type="ml-dsa-65",
            index=None,
            path=None,
            private_key_stdin=False,
            mnemonic_stdin=True,
            passphrase_stdin=False,
            password_stdin=True,
            overwrite=True,
        )
    # Submission failure with --overwrite must never touch save_wallet or existing files (#26).
    assert saved == []
    assert secret_path.read_bytes() == b"pre-existing secret"
    assert public_path.read_bytes() == b'{"ss58Address":"pre-existing"}'

    # A post-submission save failure also leaves pre-existing files untouched.
    async def ok_submit(*args, **kwargs):
        return {"verified": True}

    monkeypatch.setattr(pq, "_bind_chain", ok_submit)
    with pytest.raises(typer.Exit):
        pq.bind(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="pq_evm",
            migration_type="ml-dsa-65",
            index=None,
            path=None,
            private_key_stdin=False,
            mnemonic_stdin=True,
            passphrase_stdin=False,
            password_stdin=True,
            overwrite=True,
        )
    assert saved == [True]
    assert secret_path.read_bytes() == b"pre-existing secret"
    assert public_path.read_bytes() == b'{"ss58Address":"pre-existing"}'


def test_evm_bind_private_key_refuses_overwrite_existing_wallet(tmp_path):
    import pytest
    import typer

    wallet_dir = tmp_path / "wallets" / "pq_evm"
    wallet_dir.mkdir(parents=True)
    secret_path = wallet_dir / "coldkey"
    public_path = wallet_dir / "coldkeypub.txt"
    secret_path.write_bytes(b"first-candidate-secret")
    public_path.write_bytes(b'{"ss58Address":"first-candidate"}')

    errors = []
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda *a: (_ for _ in ()).throw(AssertionError("must refuse before RPC")),
        output=SimpleNamespace(
            json_mode=False,
            alert=lambda *a, **kw: None,
            detail=lambda *a, **kw: None,
            error=lambda msg, **kw: errors.append((msg, kw)),
            message=lambda *a, **kw: None,
        ),
        confirm=lambda *a: True,
    )
    with pytest.raises(typer.Exit) as exc:
        pq.bind(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="pq_evm",
            migration_type="ml-dsa-65",
            index=None,
            path=None,
            private_key_stdin=True,
            mnemonic_stdin=False,
            passphrase_stdin=False,
            password_stdin=True,
            overwrite=True,
        )
    assert exc.value.exit_code == 2
    assert "refusing to overwrite" in errors[0][0]
    assert secret_path.read_bytes() == b"first-candidate-secret"
    assert public_path.read_bytes() == b'{"ss58Address":"first-candidate"}'


def test_evm_bind_private_key_json_mode_emits_mnemonic_on_timeout(tmp_path, monkeypatch):
    import pytest
    import typer

    private = bytes(
        bittensor_core.evm_private_key_from_mnemonic(MNEMONIC, bittensor_core.EVM_DEFAULT_PATH)
    )
    seen_errors = []

    async def genesis(client):
        return bytes([7]) * 32

    async def precheck(*args):
        return None

    async def timeout_submit(*args, **kwargs):
        raise TimeoutError("rpc timed out after broadcast")

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(pq, "_bind_precheck", precheck)
    monkeypatch.setattr(pq, "_bind_chain", timeout_submit)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: "0x" + private.hex() if "private" in args[1] else "local-test-password",
    )
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda fn: asyncio.run(fn(None)),
        output=SimpleNamespace(
            json_mode=True,
            alert=lambda *a, **kw: None,
            detail=lambda *a, **kw: None,
            error=lambda msg, **kw: seen_errors.append((msg, kw)),
            message=lambda *a, **kw: None,
        ),
        confirm=lambda *a: True,
    )
    with pytest.raises(typer.Exit) as exc:
        pq.bind(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="pq_evm_timeout",
            migration_type="ml-dsa-65",
            index=None,
            path=None,
            private_key_stdin=True,
            mnemonic_stdin=False,
            passphrase_stdin=False,
            password_stdin=True,
            overwrite=False,
        )
    assert exc.value.exit_code == 1
    assert len(seen_errors) == 1
    assert "timed out" in seen_errors[0][0]
    mnemonic = seen_errors[0][1]["data"]["mnemonic"]
    assert len(mnemonic.split()) == 24


def test_evm_bind_restores_wallet_during_freeze_and_requires_finality(tmp_path, monkeypatch):
    import pytest

    derived = bittensor_core.evm_bind_from_mnemonic(MNEMONIC, bytes([7]) * 32)
    h160_hex = "0x" + derived["h160"].hex()
    expected_commit = {
        "alg": "MlDsa65",
        "hash": "0x" + pq.commitment(derived["pq_public"], "MlDsa65"),
    }

    # Unfinalized binding only in best block must be rejected (#83).
    class UnfinalizedClient:
        def __init__(self):
            self._substrate = SimpleNamespace(
                raw=SimpleNamespace(get_chain_finalised_head=self._fin)
            )

        async def _fin(self):
            return "0x" + "aa" * 32

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return False
            if block_hash is not None:
                return None
            return (
                expected_commit if storage[1] in ("PqCommitmentOfH160", "PqCommitmentOf") else None
            )

    with pytest.raises(ValueError, match="unfinalized"):
        asyncio.run(pq._bind_precheck(UnfinalizedClient(), h160_hex, derived["mapped_account"]))

    # Finalized matching binding must restore local wallet even while EcFrozen is True (#32).
    class FrozenFinalizedClient:
        def __init__(self):
            self._substrate = SimpleNamespace(
                raw=SimpleNamespace(get_chain_finalised_head=self._fin)
            )

        async def _fin(self):
            return "0x" + "bb" * 32

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return True
            if block_hash == "0x" + "bb" * 32:
                if storage[1] in ("PqCommitmentOfH160", "PqCommitmentOf"):
                    return expected_commit
                if storage[1] == "PqCommitmentAccountOfH160":
                    return pq._mapped_ss58(derived["mapped_account"])
                if storage[1] == "PqCommitmentH160OfAccount":
                    return h160_hex
            return None

    async def genesis(client):
        return bytes([7]) * 32

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(
        pq,
        "_bind_chain",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("restore must not submit")),
    )
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: MNEMONIC if args[1] == "BIP39 mnemonic" else "local-test-password",
    )
    details = []
    client = FrozenFinalizedClient()
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda fn: asyncio.run(fn(client)),
        output=SimpleNamespace(
            json_mode=False,
            alert=lambda *a, **kw: None,
            detail=lambda title, fields: details.append(fields),
            error=lambda *a, **kw: (_ for _ in ()).throw(AssertionError(a)),
            message=lambda *a, **kw: None,
        ),
        confirm=lambda *a: (_ for _ in ()).throw(AssertionError("restore needs no bind confirm")),
    )
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="restored_frozen_evm",
        migration_type="ml-dsa-65",
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=True,
        passphrase_stdin=False,
        password_stdin=True,
        overwrite=False,
    )
    assert details[-1]["already_bound"] is True
    assert details[-1]["wallet_saved"] is True
    assert (tmp_path / "wallets" / "restored_frozen_evm" / "coldkey").is_file()


# Real AppContext.run() timeouts during JSON-mode evm bind must still include the generated
# recovery phrase in error output after the local wallet is saved (#76).
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_evm_bind_real_app_context_timeout_emits_mnemonic_in_json(tmp_path, monkeypatch):
    import io

    import pytest
    import typer
    from rich.console import Console

    from bittensor.cli import context as cli_context
    from bittensor.cli.output import Output

    private = bytes(
        bittensor_core.evm_private_key_from_mnemonic(MNEMONIC, bittensor_core.EVM_DEFAULT_PATH)
    )

    class FakeClient:
        def __init__(self, *args, **kwargs):
            self.token_symbols = {}

        async def __aenter__(self):
            return self

        async def __aexit__(self, *args):
            return False

        async def read(self, *args, **kwargs):
            return {}

    async def genesis(client):
        return bytes([7]) * 32

    async def precheck(*args, **kwargs):
        return None

    async def timeout_submit(*args, **kwargs):
        raise TimeoutError("rpc timed out waiting for inclusion")

    monkeypatch.setattr(cli_context, "Client", FakeClient)
    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(pq, "_bind_precheck", precheck)
    monkeypatch.setattr(pq, "_bind_chain", timeout_submit)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: "0x" + private.hex() if "private" in args[1] else "local-test-password",
    )

    err_buf = io.StringIO()
    out_buf = io.StringIO()
    output = Output(json_mode=True)
    output._err = Console(file=err_buf, force_terminal=False, color_system=None)
    output._out = Console(file=out_buf, force_terminal=False, color_system=None)
    app_ctx = cli_context.AppContext(
        network="ws://127.0.0.1:9944",
        wallet_name="default",
        hotkey_name="default",
        wallet_path=str(tmp_path / "wallets"),
        assume_yes=True,
        dry_run=False,
        output=output,
    )
    with pytest.raises(typer.Exit) as exc:
        pq.bind(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="pq_evm_real_timeout",
            migration_type="ml-dsa-65",
            index=None,
            path=None,
            private_key_stdin=True,
            mnemonic_stdin=False,
            passphrase_stdin=False,
            password_stdin=True,
            overwrite=False,
        )
    assert exc.value.exit_code == 1
    payload = json.loads(err_buf.getvalue())
    assert "timed out" in payload["error"]
    assert len(payload["mnemonic"].split()) == 24
    assert (tmp_path / "wallets" / "pq_evm_real_timeout" / "coldkey").is_file()


def test_evm_bind_repairs_matching_one_sided_direct_and_commitment_bindings(tmp_path, monkeypatch):
    derived = bittensor_core.evm_bind_from_mnemonic(MNEMONIC, bytes([7]) * 32)
    h160_hex = "0x" + derived["h160"].hex()
    direct_record = {"scheme": "MlDsa65", "public": derived["pq_public"]}
    commit_record = {
        "alg": "MlDsa65",
        "hash": "0x" + pq.commitment(derived["pq_public"], "MlDsa65"),
    }

    async def genesis(client):
        return bytes([7]) * 32

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: MNEMONIC if args[1] == "BIP39 mnemonic" else "local-test-password",
    )
    monkeypatch.setattr(
        pq,
        "resolve_evm_recipient",
        lambda _sub, _h160: _async_recipient(pq._mapped_ss58(derived["mapped_account"])),
    )

    # 1. Pre-existing one-sided H160 direct binding -> repairs using bind_h160_with_ec_signature.
    seen_calls = []

    class DirectRepairClient:
        def __init__(self):
            self._substrate = SimpleNamespace(raw=SimpleNamespace(compose_call=self._compose))
            self.repaired = False

        async def _compose(self, pallet, function, params):
            seen_calls.append((pallet, function, params))
            self.repaired = True
            return SimpleNamespace(data=b"\x01")

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return False
            if storage == ("PqKeys", "PqKeyOfH160"):
                return direct_record
            if storage == ("PqKeys", "PqKeyOf"):
                return direct_record if self.repaired else None
            return None

    async def ok_submit(client, call):
        return SimpleNamespace(success=True, block_hash="0x01", message="ok")

    monkeypatch.setattr(pq, "submit_unsigned", ok_submit)
    direct_client = DirectRepairClient()
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda fn: asyncio.run(fn(direct_client)),
        output=SimpleNamespace(
            json_mode=False,
            alert=lambda *a, **kw: None,
            detail=lambda *a, **kw: None,
            error=lambda *a, **kw: (_ for _ in ()).throw(AssertionError(a)),
            message=lambda *a, **kw: None,
        ),
        confirm=lambda *a: True,
    )
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="repaired_direct",
        migration_type="ml-dsa-65",
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=True,
        passphrase_stdin=False,
        password_stdin=True,
        overwrite=False,
    )
    assert seen_calls[-1][1] == "bind_h160_with_ec_signature"
    assert seen_calls[-1][2]["eth_signature"] == bytes(derived["eth_signature"])
    assert seen_calls[-1][2]["pq_public"] == bytes(derived["pq_public"])

    # 2. Pre-existing one-sided native commitment -> repairs using bind_h160_with_commitment.
    class CommitRepairClient:
        def __init__(self):
            self._substrate = SimpleNamespace(raw=SimpleNamespace(compose_call=self._compose))
            self.repaired = False

        async def _compose(self, pallet, function, params):
            seen_calls.append((pallet, function, params))
            self.repaired = True
            return SimpleNamespace(data=b"\x01")

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return False
            if storage == ("PqKeys", "PqCommitmentOf"):
                return commit_record
            if storage == ("PqKeys", "PqCommitmentOfH160"):
                return commit_record if self.repaired else None
            if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                return pq._mapped_ss58(derived["mapped_account"]) if self.repaired else None
            if storage == ("PqKeys", "PqCommitmentH160OfAccount"):
                return h160_hex if self.repaired else None
            return None

    commit_client = CommitRepairClient()
    app_ctx.run = lambda fn: asyncio.run(fn(commit_client))
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="repaired_commit",
        migration_type="ml-dsa-65",
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=True,
        passphrase_stdin=False,
        password_stdin=True,
        overwrite=False,
    )
    assert seen_calls[-1][1] == "bind_h160_with_commitment"
    assert h160_hex == "0x" + seen_calls[-1][2]["address"].hex()


async def _async_recipient(account: str):
    return SimpleNamespace(account=account)


def test_evm_bind_private_key_emits_mnemonic_in_quiet_and_json_modes(tmp_path, monkeypatch):
    private = bytes(
        bittensor_core.evm_private_key_from_mnemonic(MNEMONIC, bittensor_core.EVM_DEFAULT_PATH)
    )
    seen_mnemonic = []
    seen_details = []
    seen_clear = []

    async def genesis(client):
        return bytes([7]) * 32

    async def precheck(*args):
        return None

    async def bind_chain(client, app_ctx, derivation):
        return {"address": "0x" + derivation["h160"].hex(), "verified": True}

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(pq, "_bind_precheck", precheck)
    monkeypatch.setattr(pq, "_bind_chain", bind_chain)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: "0x" + private.hex() if "private" in args[1] else "local-test-password",
    )
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda fn: asyncio.run(fn(None)),
        output=SimpleNamespace(
            json_mode=True,
            alert=lambda *a, **kw: None,
            detail=lambda title, fields: seen_details.append(fields),
            error=lambda *a, **kw: (_ for _ in ()).throw(AssertionError(a)),
            message=lambda *a, **kw: None,
            mnemonic=lambda role, phrase: seen_mnemonic.append((role, phrase)),
            mnemonic_clear_hint=lambda: seen_clear.append(True),
        ),
        confirm=lambda *a: True,
    )
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="pq_evm_priv",
        migration_type="ml-dsa-65",
        index=None,
        path=None,
        private_key_stdin=True,
        mnemonic_stdin=False,
        passphrase_stdin=False,
        password_stdin=True,
        overwrite=False,
    )
    assert len(seen_mnemonic) == 1
    assert seen_details[-1]["mnemonic"] == seen_mnemonic[0][1]
    assert seen_clear == [True]


def test_pq_evm_call_requires_consent_honors_dry_run_and_separates_errors(tmp_path, monkeypatch):
    import pytest

    h160 = bytes([3]) * 20
    mapped = bytes(bittensor_core.evm_mapped_account(h160))
    wallet_dir = tmp_path / "pq_evm"
    wallet_dir.mkdir(parents=True)
    (wallet_dir / "coldkey").write_bytes(b"encrypted")
    (wallet_dir / "coldkeypub.txt").write_text(
        json.dumps({"ss58Address": pq._mapped_ss58(mapped), "h160": "0x" + h160.hex()})
    )

    unlocked = []

    async def fail_unlock(*args, **kwargs):
        unlocked.append(True)
        raise AssertionError("unlock must not happen before dry_run/confirm")

    monkeypatch.setattr(pq, "_authorized_wallet", fail_unlock)

    # dry_run returns preview without unlocking or confirming (#25).
    dry_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        dry_run=True,
        output=SimpleNamespace(transaction_card=lambda *a: None),
        confirm=lambda *a: (_ for _ in ()).throw(AssertionError("no confirm on dry_run")),
    )
    preview = asyncio.run(
        pq._pq_evm_call(None, dry_ctx, "pq_evm", bytes(20), b"", 10, 100_000, 1, False)
    )
    assert preview["dry_run"] is True
    assert not unlocked

    # Refused confirmation prevents unlock and submission (#47).
    refuse_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        dry_run=False,
        confirm=lambda *a: (_ for _ in ()).throw(RuntimeError("user declined")),
    )
    with pytest.raises(RuntimeError, match="user declined"):
        asyncio.run(
            pq._pq_evm_call(None, refuse_ctx, "pq_evm", bytes(20), b"", 10, 100_000, 1, False)
        )
    assert not unlocked

    # Submission/dispatch failure vs EVM ExecutedFailed revert are surfaced distinctly (#85).
    async def ok_unlock(*args, **kwargs):
        return SimpleNamespace(ss58_address="mapped"), mapped, "0x" + h160.hex()

    class Raw:
        async def compose_call(self, *args):
            return b"call"

    client = SimpleNamespace(_substrate=SimpleNamespace(raw=Raw()))
    monkeypatch.setattr(pq, "_authorized_wallet", ok_unlock)

    async def unknown_outcome(*args):
        return SimpleNamespace(
            success=False,
            message="connection lost",
            error=None,
            data={"submission_outcome_unknown": True},
            events=[],
        )

    monkeypatch.setattr(pq, "submit_pq_call", unknown_outcome)
    with pytest.raises(ValueError, match="submission outcome unknown"):
        asyncio.run(
            pq._pq_evm_call(
                client,
                SimpleNamespace(dry_run=False),
                "pq_evm",
                bytes(20),
                b"",
                0,
                100_000,
                1,
                False,
                _reviewed=True,
            )
        )

    async def dispatch_err(*args):
        return SimpleNamespace(
            success=False,
            message="PqKeys::NotBound",
            error=None,
            data={},
            events=[],
        )

    monkeypatch.setattr(pq, "submit_pq_call", dispatch_err)
    with pytest.raises(ValueError, match="PqKeys::NotBound"):
        asyncio.run(
            pq._pq_evm_call(
                client,
                SimpleNamespace(dry_run=False),
                "pq_evm",
                bytes(20),
                b"",
                0,
                100_000,
                1,
                False,
                _reviewed=True,
            )
        )

    async def evm_revert(*args):
        return SimpleNamespace(
            success=True,
            message="Success",
            error=None,
            data={},
            events=[
                {
                    "event": {
                        "module_id": "EVM",
                        "event_id": "ExecutedFailed",
                        "attributes": {"exit_reason": "Revert"},
                    }
                }
            ],
        )

    monkeypatch.setattr(pq, "submit_pq_call", evm_revert)
    with pytest.raises(ValueError, match="EVM execution failed: Revert"):
        asyncio.run(
            pq._pq_evm_call(
                client,
                SimpleNamespace(dry_run=False),
                "pq_evm",
                bytes(20),
                b"",
                0,
                100_000,
                1,
                False,
                _reviewed=True,
            )
        )


# `btcli evm bind` must preserve the matched rolling index (> 0) when repairing
# one-sided or missing-link P-384 commitments, and must not report already_bound
# or authorize calls when PqCommitmentAccountOfH160 / PqCommitmentH160OfAccount
# links are missing (#37).
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_evm_bind_repairs_rotated_p384_and_missing_commitment_links(tmp_path, monkeypatch):
    import pytest

    genesis_bytes = bytes([7]) * 32
    path = bittensor_core.EVM_DEFAULT_PATH
    key = bittensor_core.evm_pq_key_from_mnemonic(MNEMONIC, path, None)
    derived = bittensor_core.evm_bind_from_mnemonic(MNEMONIC, genesis_bytes, path, None)
    h160_bytes = bytes(derived["h160"])
    h160_hex = "0x" + h160_bytes.hex()
    mapped = bytes(derived["mapped_account"])
    mapped_ss58 = pq._mapped_ss58(mapped)
    eth_priv = bytes(bittensor_core.evm_private_key_from_mnemonic(MNEMONIC, path, None))

    rotated = key.p384_rolling_keypair(2)
    rotated_commit_bytes = bytes(rotated.commitment)
    rotated_commit_record = {"alg": "P384Rolling", "hash": "0x" + rotated_commit_bytes.hex()}
    expected_rotated_sig = bytes(
        bittensor_core.evm_commitment_signature_from_private_key(
            eth_priv, genesis_bytes, h160_bytes, bytes(rotated.public_key), 0
        )
    )
    index0_commit_bytes = bytes(key.p384_rolling_keypair(0).commitment)
    assert rotated_commit_bytes != index0_commit_bytes

    async def genesis(client):
        return genesis_bytes

    async def ok_submit(client, call):
        return SimpleNamespace(success=True, block_hash="0x02", message="ok")

    monkeypatch.setattr(pq, "_chain_genesis", genesis)
    monkeypatch.setattr(pq, "submit_unsigned", ok_submit)
    monkeypatch.setattr(
        pq,
        "_secret",
        lambda *args: MNEMONIC if args[1] == "BIP39 mnemonic" else "local-test-password",
    )
    monkeypatch.setattr(
        pq,
        "resolve_evm_recipient",
        lambda _sub, _h160: _async_recipient(mapped_ss58),
    )

    # 1. One-sided native P-384 rolling commitment rotated to index 2 -> must sign & submit
    # index-2 commitment (not index-0).
    seen_calls = []

    class RotatedOneSidedClient:
        def __init__(self):
            self._substrate = SimpleNamespace(raw=SimpleNamespace(compose_call=self._compose))
            self.repaired = False

        async def _compose(self, pallet, function, params):
            seen_calls.append((pallet, function, params))
            self.repaired = True
            return SimpleNamespace(data=b"\x01")

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return False
            if storage == ("PqKeys", "PqCommitmentOf"):
                return rotated_commit_record
            if storage == ("PqKeys", "PqCommitmentOfH160"):
                return rotated_commit_record if self.repaired else None
            if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                return mapped_ss58 if self.repaired else None
            if storage == ("PqKeys", "PqCommitmentH160OfAccount"):
                return h160_hex if self.repaired else None
            return None

    details = []
    client1 = RotatedOneSidedClient()
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path / "wallets"),
        dry_run=False,
        run=lambda fn: asyncio.run(fn(client1)),
        output=SimpleNamespace(
            json_mode=False,
            alert=lambda *a, **kw: None,
            detail=lambda title, fields: details.append((title, fields)),
            error=lambda *a, **kw: (_ for _ in ()).throw(AssertionError(a)),
            message=lambda *a, **kw: None,
        ),
        confirm=lambda *a: True,
    )
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="repaired_p384_idx2",
        migration_type="p384-rolling",
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=True,
        passphrase_stdin=False,
        password_stdin=True,
        overwrite=False,
    )
    assert len(seen_calls) == 1
    assert seen_calls[-1][1] == "bind_h160_with_commitment"
    assert seen_calls[-1][2]["commitment"]["hash"] == rotated_commit_bytes
    assert seen_calls[-1][2]["eth_signature"] == expected_rotated_sig
    assert details[-1][1]["verified"] is True

    # 2. Both PqCommitmentOfH160 and PqCommitmentOf exist at rotated index 2, but reverse
    # account links are missing -> must NOT short-circuit as already_bound; must repair!
    class MissingLinksClient:
        def __init__(self):
            self._substrate = SimpleNamespace(raw=SimpleNamespace(compose_call=self._compose))
            self.repaired = False

        async def _compose(self, pallet, function, params):
            seen_calls.append((pallet, function, params))
            self.repaired = True
            return SimpleNamespace(data=b"\x01")

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return False
            if storage in (("PqKeys", "PqCommitmentOfH160"), ("PqKeys", "PqCommitmentOf")):
                return rotated_commit_record
            if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                return mapped_ss58 if self.repaired else None
            if storage == ("PqKeys", "PqCommitmentH160OfAccount"):
                return h160_hex if self.repaired else None
            return None

    client2 = MissingLinksClient()
    app_ctx.run = lambda fn: asyncio.run(fn(client2))
    pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="repaired_p384_links",
        migration_type="p384-rolling",
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=True,
        passphrase_stdin=False,
        password_stdin=True,
        overwrite=False,
    )
    assert len(seen_calls) == 2
    assert seen_calls[-1][1] == "bind_h160_with_commitment"
    assert seen_calls[-1][2]["commitment"]["hash"] == rotated_commit_bytes
    assert seen_calls[-1][2]["eth_signature"] == expected_rotated_sig
    assert details[-1][1].get("already_bound") is not True

    # 3. _authorized_wallet refuses commitment calls when PqCommitmentAccountOfH160 is missing.
    class UnlinkedAuthorizedClient:
        async def query(self, storage, args=None):
            if storage in (("PqKeys", "PqCommitmentOfH160"), ("PqKeys", "PqCommitmentOf")):
                return rotated_commit_record
            if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                return None
            raise AssertionError(storage)

    monkeypatch.setattr(pq, "_password", lambda *a, **kw: "local-test-password")
    with pytest.raises(ValueError, match="account link is missing"):
        asyncio.run(
            pq._authorized_wallet(
                UnlinkedAuthorizedClient(),
                SimpleNamespace(wallet_path=str(tmp_path / "wallets")),
                "repaired_p384_links",
                False,
            )
        )
