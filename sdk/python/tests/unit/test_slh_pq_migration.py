"""Offline SLH-DSA-SHAKE-128s migration wallet tests."""

import asyncio
import json
import stat
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import bittensor_core
import pytest
from typer.testing import CliRunner

from bittensor import pq_migration as pq
from bittensor._transport import extrinsics as ex
from bittensor._transport.codec import RuntimeCodec
from bittensor.cli.main import app
from bittensor.sp_core import ss58_encode
from bittensor.wallet import Wallet


def _golden_codec() -> RuntimeCodec:
    fixture = json.loads((Path(__file__).parents[1] / "fixtures" / "golden.json").read_text())
    metadata = bytes.fromhex(fixture["metadata"]["v15_hex"].removeprefix("0x"))
    return RuntimeCodec(metadata[metadata.index(b"meta") :], spec_version=1, transaction_version=1)


def test_slh_keyfile_and_signer_round_trip(tmp_path):

    source = Wallet("source", path=str(tmp_path))
    source.regenerate_coldkey(seed=bytes([7]) * 32, use_password=False, suppress=True)
    key = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(bytes([7]) * 32)
    assert len(bytes(key.public_key)) == 32
    binding = key.sign_ec_binding(bytes([8]) * 32, bytes([9]) * 32)
    assert len(binding) == 7856

    destination = Wallet("slh", path=str(tmp_path))
    pq.save_wallet(
        key, source, destination, "local-test-password", pq_key_type="slh-dsa-shake-128s"
    )
    loaded, _ = bittensor_core.SlhPqMigrationKeypair.load(
        destination.coldkey_file.path, "local-test-password"
    )
    assert loaded.public_key == key.public_key
    signer = pq.unlock_pq_signer(destination, password="local-test-password")
    assert signer.signature_version == 6
    assert len(signer.sign(b"payload")) == 32 + 7856
    assert pq.local_binding(destination) == (True, True, pq.fingerprint(bytes(key.public_key)))


def test_slh_keyfile_save_refuses_implicit_overwrite_and_sets_0600(tmp_path):
    key = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(bytes([7]) * 32)
    path = tmp_path / "coldkey"
    path.write_bytes(b"existing slh key")
    path.chmod(0o644)
    mode_before = stat.S_IMODE(path.stat().st_mode)
    with pytest.raises(FileExistsError):
        key.save(str(path), "local-test-password", bytes([7]) * 32)
    assert path.read_bytes() == b"existing slh key"
    assert stat.S_IMODE(path.stat().st_mode) == mode_before
    key.save(str(path), "local-test-password", bytes([7]) * 32, overwrite=True)
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert not list(tmp_path.glob("*.tmp"))


def test_slh_wallet_signer_and_transport(monkeypatch):
    address = bytes([9]) * 32
    wallet = SimpleNamespace(
        coldkeypub=SimpleNamespace(ss58_address=ss58_encode(address)),
        coldkey_file=SimpleNamespace(path="unused"),
        coldkeypub_file=SimpleNamespace(path="unused"),
    )
    monkeypatch.setattr(pq, "wallet_scheme", lambda wallet: "slh-dsa-shake-128s")
    wrapped = pq.PqMigrationSigner(wallet, password="unused")
    assert wrapped.crypto_type == 6
    codec = _golden_codec()
    call = b"\x00\x00" + bytes(4)
    unsigned = ex.prepare_extrinsic(
        codec,
        call,
        address=wallet.coldkeypub.ss58_address,
        public_key=address,
        crypto_type=6,
        era="00",
        nonce=0,
        genesis_hash="0x" + "08" * 32,
        era_block_hash="0x" + "08" * 32,
        _pq_migration=True,
    )
    signature = address + bytes([4]) * 7856
    # On pre-501 golden.json metadata, the real RuntimeCodec must forward into
    # bittensor_core.Runtime.encode_slh_pq_migration_extrinsic (no AttributeError)
    # and fail only because golden.json lacks signature variant index 6.
    with pytest.raises(ValueError, match="no signature variant with index 6"):
        ex.attach_signature(codec, unsigned, signature)

    # Verify RuntimeCodec.encode_slh_pq_migration_extrinsic forwards all kwargs
    # cleanly to self._rt.encode_slh_pq_migration_extrinsic and normalizes output.
    recorded: list[tuple[bytes, dict]] = []

    class _FakeRuntime:
        def __getattr__(self, name):
            return getattr(codec._rt, name)

        def encode_slh_pq_migration_extrinsic(self, call_data, **kwargs):
            recorded.append((bytes(call_data), dict(kwargs)))
            return (b"\xde\xad\xbe\xef", bytes([0xAA]) * 32)

    monkeypatch.setattr(codec, "_rt", _FakeRuntime())
    result = ex.attach_signature(codec, unsigned, signature)
    assert result.data == b"\xde\xad\xbe\xef"
    assert result.extrinsic_hash == "0x" + "aa" * 32
    assert len(recorded) == 1
    assert recorded[0][0] == call
    assert recorded[0][1]["public_key"] == address
    assert recorded[0][1]["signature"] == bytes([4]) * 7856
    assert recorded[0][1]["signature_version"] == 6

    quoted = asyncio.run(
        ex.create_signed_extrinsic(
            codec,
            call,
            wrapped,
            era="00",
            nonce=0,
            genesis_hash="0x" + "08" * 32,
            era_block_hash="0x" + "08" * 32,
            signature=signature,
        )
    )
    assert quoted.data == result.data
    assert quoted.extrinsic_hash == result.extrinsic_hash


def test_slh_pq_status_normalizes_runtime_scheme(monkeypatch):
    from bittensor.cli.commands import wallet as wallet_commands

    address = ss58_encode(bytes([9]) * 32)
    wallet = SimpleNamespace(coldkeypub=SimpleNamespace(ss58_address=address))
    app_ctx = SimpleNamespace(
        wallet=lambda: wallet,
        resolve_address=lambda *args: address,
        run=lambda callback: asyncio.run(callback(SimpleNamespace(query=Mock()))),
        output=Mock(),
    )
    bound = {"scheme": "SlhDsaShake128s", "public": "0x" + "11" * 32}

    async def gather(*queries):
        return bound, None, True

    monkeypatch.setattr(wallet_commands, "ctx_of", lambda ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *args, **kwargs: None)
    monkeypatch.setattr(wallet_commands.asyncio, "gather", gather)
    monkeypatch.setattr(
        pq, "local_binding", lambda wallet: (True, True, pq.fingerprint(bytes([17]) * 32))
    )
    monkeypatch.setattr(pq, "wallet_scheme", lambda wallet: "slh-dsa-shake-128s")
    ctx = SimpleNamespace(obj=app_ctx)
    wallet_commands.pq_status(ctx)
    fields = app_ctx.output.detail.call_args.args[1]
    assert fields["scheme"] == "slh-dsa-shake-128s"
    assert fields["local_wallet_match"] is True
    monkeypatch.setattr(pq, "wallet_scheme", lambda wallet: "ml-dsa-65")
    wallet_commands.pq_status(ctx)
    assert app_ctx.output.detail.call_args.args[1]["local_wallet_match"] is False


def test_slh_facade_routing_and_fee_placeholder(monkeypatch):
    from bittensor._transport import interface
    from bittensor._transport.interface import SubstrateConnection

    key = SimpleNamespace(
        crypto_type=6,
        is_pq_migration=True,
        scheme="slh-dsa-shake-128s",
        ss58_address=ss58_encode(bytes([9]) * 32),
    )

    async def check_signing():
        connection = object.__new__(SubstrateConnection)
        connection._sign_hashed = Mock()
        connection._runtimes = SimpleNamespace(codec_at=Mock())
        connection.genesis_hash = Mock()
        connection._normalize_era = Mock()
        signed = object()
        assemble = Mock()
        monkeypatch.setattr(interface, "_sign_and_assemble", assemble)

        async def codec_at(block):
            return "codec"

        async def genesis_hash():
            return "0x" + "11" * 32

        async def normalize_era(era):
            return era, "0x" + "11" * 32

        async def assemble_result(*args, **kwargs):
            return signed

        connection._runtimes.codec_at = codec_at
        connection.genesis_hash = genesis_hash
        connection._normalize_era = normalize_era
        assemble.side_effect = assemble_result
        assert (
            await connection.sign_without_nonce_tracking(
                b"call", key, nonce=0, signature=b"signature"
            )
            is signed
        )
        connection._sign_hashed.assert_not_called()

        connection.sign_without_nonce_tracking = Mock()
        connection._session = SimpleNamespace(request=Mock())
        connection._runtimes.codec_at = codec_at

        async def payment(*args, **kwargs):
            assert len(kwargs["signature"]) == 32 + 7856
            return SimpleNamespace(data=b"signed")

        async def request(*args):
            return "0x00"

        connection.sign_without_nonce_tracking = payment
        connection._session.request = request
        monkeypatch.setattr(interface, "decode_runtime_api_result", lambda *args: "fee")
        assert await connection.get_payment_info(b"call", key, nonce=0) == "fee"

    asyncio.run(check_signing())


def test_slh_cli_accepts_type_and_generate_options():
    result = CliRunner().invoke(
        app,
        [
            "wallet",
            "migrate",
            "--pq-wallet-name",
            "slh",
            "--type",
            "slh-dsa-shake-128s",
            "--generate-pq",
            "--help",
        ],
    )
    assert result.exit_code == 0
