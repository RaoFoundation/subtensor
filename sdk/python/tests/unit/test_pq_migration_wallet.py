"""Offline ML-DSA-65 migration wallet and transport tests."""

import stat
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import bittensor_core
import pytest
from typer.testing import CliRunner

from bittensor import pq_migration as pq
from bittensor import wallets
from bittensor._transport import extrinsics as ex
from bittensor.cli.main import app
from bittensor.sp_core import Keypair, ss58_encode
from bittensor.wallet import Wallet


def test_migrate_rejects_zk_and_unsupported_type_offline():
    for options in (("--zk",), ("--type", "falcon")):
        result = CliRunner().invoke(
            app, ["--yes", "wallet", "migrate", "--pq-wallet-name", "new", *options]
        )
        assert result.exit_code != 0
        assert result.output


def test_generated_key_and_freeze_cli_options():
    key = bittensor_core.PqMigrationKeypair.generate()
    assert len(bytes(key.public_key)) == 1952
    for options in (
        [
            "wallet",
            "migrate",
            "--pq-wallet-name",
            "generated",
            "--generate-pq",
            "--help",
        ],
        ["wallet", "set-ec-frozen", "--frozen", "true", "--help"],
    ):
        result = CliRunner().invoke(app, options)
        assert result.exit_code == 0


def test_mini_secret_supports_raw_seed_and_verifies_address(tmp_path, monkeypatch):
    wallet = Wallet("pq-test", path=str(tmp_path))
    wallet.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )
    coldkey = wallet.get_coldkey()
    assert pq.mini_secret(wallet, coldkey) == bytes([7]) * 32
    monkeypatch.setattr(pq, "_read_stdin_secret", lambda: bytes([8]) * 32)
    with pytest.raises(ValueError, match="does not reproduce"):
        pq.mini_secret(wallet, coldkey, seed_stdin=True)


def test_mini_secret_rejects_derivation_and_expanded_private_key(tmp_path, monkeypatch):
    monkeypatch.setattr(
        Keypair,
        "create_from_mnemonic",
        lambda *args, **kwargs: Keypair.create_from_uri("//Alice"),
    )
    monkeypatch.setattr(
        Keypair,
        "create_from_private_key",
        lambda *args, **kwargs: Keypair.create_from_uri("//Alice"),
    )
    for value, keyword in (
        ("a-mnemonic-with-a-derivation-path", "mnemonic"),
        ("0x" + "11" * 64, "private_key"),
    ):
        wallet = Wallet("pq-test", path=str(tmp_path / keyword))
        wallet.regenerate_coldkey(
            use_password=False, suppress=True, overwrite=True, **{keyword: value}
        )
        with pytest.raises(ValueError, match="no base sr25519 mini secret"):
            pq.mini_secret(wallet, wallet.get_coldkey())


def test_mini_secret_supports_mnemonic_and_rejects_other_scheme(tmp_path):
    wallet = Wallet("pq-test", path=str(tmp_path / "mnemonic"))
    wallet.regenerate_coldkey(
        mnemonic="bottom drive obey lake curtain smoke basket hold race lonely fit walk",
        use_password=False,
        suppress=True,
    )
    assert len(pq.mini_secret(wallet, wallet.get_coldkey())) == 32
    other = SimpleNamespace(crypto_type=wallets.CRYPTO_ED25519)
    with pytest.raises(ValueError, match="no base sr25519 mini secret"):
        pq.mini_secret(wallet, other)


def test_pq_wallet_encryption_binding_and_public_match(tmp_path):
    source = Wallet("source", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([7]) * 32)
    destination = Wallet("pq", path=str(tmp_path))
    pq.save_wallet(key, source, destination, "local-test-password")
    signer = pq.unlock_pq_signer(destination, password="local-test-password")
    assert destination.coldkeypub.crypto_type == wallets.CRYPTO_SR25519
    assert bytes(signer.bound_address) == bytes(
        bittensor_core.ss58_decode(source.coldkeypub.ss58_address)
    )
    assert pq.local_binding(destination) == (True, True, pq.fingerprint(bytes(key.public_key)))
    assert b"secretSeed" not in Path(destination.coldkeypub_file.path).read_bytes()


# PQ keyfile replacement requires explicit approval and preserves the existing key.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_pq_keyfile_save_refuses_implicit_overwrite(tmp_path):
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([7]) * 32)
    path = tmp_path / "coldkey"
    path.write_bytes(b"existing key")
    with pytest.raises(FileExistsError):
        key.save(str(path), "local-test-password", bytes([7]) * 32)
    assert path.read_bytes() == b"existing key"
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    key.save(str(path), "local-test-password", bytes([7]) * 32, overwrite=True)
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert not list(tmp_path.glob("*.tmp"))


# PQ wallet saves must not silently replace either existing keyfile.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_pq_wallet_save_requires_overwrite_and_preserves_existing_files(tmp_path):
    source = Wallet("source", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([7]) * 32)
    destination = Wallet("pq", path=str(tmp_path))
    pq.save_wallet(key, source, destination, "local-test-password")
    public_path = Path(destination.coldkeypub_file.path)
    secret_path = Path(destination.coldkey_file.path)
    previous = (public_path.read_bytes(), secret_path.read_bytes())
    with pytest.raises(FileExistsError):
        pq.save_wallet(key, source, destination, "local-test-password")
    assert (public_path.read_bytes(), secret_path.read_bytes()) == previous
    pq.save_wallet(key, source, destination, "local-test-password", overwrite=True)


def test_unlocked_pq_signer_retains_migration_identity():
    from bittensor.signing import resolve_signer

    wrapped = SimpleNamespace(
        coldkey=SimpleNamespace(is_pq_migration=True), coldkeypub=None, hotkey=None
    )
    assert resolve_signer(wrapped) is wrapped.coldkey


# PQ transport retains the exact account and signature wire shape.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_pq_signature_wire_shape_is_single_mldsa_variant():
    address = bytes([7]) * 32
    signer = bittensor_core.PqMigrationKeypair.from_mini_secret(address).signer(address)
    signature = bytes(signer.sign(b"local wire test"))
    assert signature == address + bytes([4]) * 3309
    assert len(signature) == 3341
    assert signer.signature_version == 3


def test_full_payload_pq_transport(monkeypatch):
    address = bytes([9]) * 32
    call = bytes(range(200)) * 2
    parts = (call, bytes([1]) * 16, bytes([2]) * 32)
    codec = SimpleNamespace(spec_version=1, transaction_version=1, extrinsic_version=4)
    codec.signature_payload_parts = lambda *args, **kwargs: parts
    codec.call_data = lambda value: value
    codec.signed_extension_identifiers = lambda: []
    kwargs = dict(
        address=ss58_encode(address),
        public_key=address,
        era="00",
        nonce=0,
        genesis_hash="0x" + "08" * 32,
        era_block_hash="0x" + "08" * 32,
    )
    ordinary = ex.prepare_extrinsic(codec, call, crypto_type=1, **kwargs)
    unsigned = ex.prepare_extrinsic(codec, call, crypto_type=3, _pq_migration=True, **kwargs)
    assert len(ordinary.payload) == 32
    assert unsigned.payload == b"".join(parts)
    signature = address + bytes([4]) * 3309
    encoded = Mock(return_value=(b"signed", b"hash"))
    monkeypatch.setattr(codec, "encode_pq_commitment_extrinsic", encoded, raising=False)
    monkeypatch.setattr(ex, "_normalize_signature", lambda value, version: (value, version))
    ex.attach_signature(codec, unsigned, signature)
    assert encoded.call_args.kwargs["signature"] == signature[32:]
    assert encoded.call_args.kwargs["public_key"] == address
    with pytest.raises(ValueError, match="linked account"):
        ex.attach_signature(codec, unsigned, bytes([3]) * 32 + signature[32:])
