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
from bittensor.sp_core import CRYPTO_ECDSA, Keypair, ss58_encode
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
    ed_wallet = Wallet("pq-ed25519", path=str(tmp_path / "ed25519"))
    ed_wallet.regenerate_coldkey(
        seed=bytes([9]) * 32,
        crypto_type=wallets.CRYPTO_ED25519,
        use_password=False,
        suppress=True,
    )
    assert pq.mini_secret(ed_wallet, ed_wallet.get_coldkey()) == bytes([9]) * 32
    other = SimpleNamespace(crypto_type=CRYPTO_ECDSA)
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
    path.chmod(0o644)
    mode_before = stat.S_IMODE(path.stat().st_mode)
    with pytest.raises(FileExistsError):
        key.save(str(path), "local-test-password", bytes([7]) * 32)
    assert path.read_bytes() == b"existing key"
    assert stat.S_IMODE(path.stat().st_mode) == mode_before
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

    account = bytes([7]) * 32
    ss58 = ss58_encode(account)
    coldkey = SimpleNamespace(
        is_pq_migration=True, ss58_address=ss58, public_key=account, crypto_type=3
    )
    matching_pub = SimpleNamespace(ss58_address=ss58, public_key=account, crypto_type=1)
    wrapped = SimpleNamespace(coldkey=coldkey, coldkeypub=matching_pub, hotkey=None)
    assert resolve_signer(wrapped) is wrapped.coldkey

    missing_pub = SimpleNamespace(coldkey=coldkey, coldkeypub=None, hotkey=None)
    with pytest.raises(ValueError, match="matching public coldkey view"):
        resolve_signer(missing_pub)

    other = bytes([8]) * 32
    mismatched_pub = SimpleNamespace(
        ss58_address=ss58_encode(other), public_key=other, crypto_type=1
    )
    mismatched = SimpleNamespace(coldkey=coldkey, coldkeypub=mismatched_pub, hotkey=None)
    with pytest.raises(ValueError, match="does not match the public wallet"):
        resolve_signer(mismatched)


# PQ transport retains the exact account and signature wire shape.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_pq_signature_wire_shape_is_single_mldsa_variant():
    address = bytes([7]) * 32
    keypair = bittensor_core.PqMigrationKeypair.from_mini_secret(address)
    signer = keypair.signer(address)
    payload = b"local wire test"
    signature = bytes(signer.sign(payload))
    assert signature[:32] == address
    assert len(signature) == 3341
    assert signer.signature_version == 3
    assert bittensor_core.verify_pq_transaction(bytes(keypair.public_key), payload, signature[32:])
    assert not bittensor_core.verify_pq_transaction(
        bytes(keypair.public_key), b"tampered payload", signature[32:]
    )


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
    assert unsigned.payload == b"bittensor/pq-keys/account-tx/v2" + address + b"".join(parts)
    signature = address + bytes([4]) * 3309
    encoded = Mock(return_value=(b"signed", b"hash"))
    monkeypatch.setattr(codec, "encode_pq_commitment_extrinsic", encoded, raising=False)
    monkeypatch.setattr(ex, "_normalize_signature", lambda value, version: (value, version))
    ex.attach_signature(codec, unsigned, signature)
    assert encoded.call_args.kwargs["signature"] == signature[32:]
    assert encoded.call_args.kwargs["public_key"] == address
    with pytest.raises(ValueError, match="linked account"):
        ex.attach_signature(codec, unsigned, bytes([3]) * 32 + signature[32:])


def test_legacy_supplied_signature_and_pq_fee_placeholders():
    import asyncio

    from bittensor._transport.interface import (
        SubstrateConnection,
        _fee_placeholder_signature,
    )
    from bittensor.sp_core import (
        CRYPTO_ECDSA,
        CRYPTO_ED25519,
        CRYPTO_SR25519,
        ECDSA_SIGNATURE_LEN,
        is_hashed_account_key,
    )

    address = bytes([9]) * 32
    ss58 = ss58_encode(address)

    # Legacy supplied signatures must route to encode_signed_extrinsic, not PQ encoding.
    encoded = Mock(return_value=(b"legacy-signed", "0x" + "11" * 32))
    codec = SimpleNamespace(encode_signed_extrinsic=encoded)
    for crypto_type, sig_len in (
        (CRYPTO_ED25519, 64),
        (CRYPTO_SR25519, 64),
        (CRYPTO_ECDSA, ECDSA_SIGNATURE_LEN),
    ):
        kp = SimpleNamespace(
            crypto_type=crypto_type,
            public_key=address,
            ss58_address=ss58,
        )
        placeholder = _fee_placeholder_signature(kp)
        assert len(placeholder) == sig_len
        signed = asyncio.run(
            ex.create_signed_extrinsic(
                codec,
                b"call",
                kp,
                era="00",
                nonce=0,
                genesis_hash="0x" + "08" * 32,
                era_block_hash="0x" + "08" * 32,
                signature=placeholder,
            )
        )
        assert signed.data == b"legacy-signed"
        assert encoded.call_args.kwargs["signature_version"] == crypto_type

    # PQ placeholders carry account prefix and valid SCALE compact prefixes for v5 reveal.
    v5_kp = SimpleNamespace(
        is_pq_migration=True,
        is_pq_commitment_reveal=True,
        crypto_type=5,
        public_key=address,
        ss58_address=ss58,
    )
    v5_placeholder = _fee_placeholder_signature(v5_kp)
    assert len(v5_placeholder) == 32 + 1954 + 3311
    assert v5_placeholder[:32] == address
    assert v5_placeholder[32:34] == b"\x81\x1e"
    assert v5_placeholder[34 + 1952 : 34 + 1952 + 2] == b"\xb5\x33"

    # PQ migration signers with crypto_type 4/6 are never treated as hashed accounts (#80).
    for variant in (3, 4, 5, 6):
        pq_kp = SimpleNamespace(is_pq_migration=True, crypto_type=variant)
        assert not is_hashed_account_key(pq_kp)
        assert not wallets.requires_registration(pq_kp)

    # Shielded fee quote for unrevealed ML-DSA uses v3 inner and v5 outer without mutating signer.
    ml_kp = SimpleNamespace(
        is_pq_migration=True,
        is_p384_rolling=False,
        scheme="ml-dsa-65",
        crypto_type=3,
        public_key=address,
        ss58_address=ss58,
    )
    conn = object.__new__(SubstrateConnection)
    seen: list[tuple[int, int]] = []

    async def next_for(_addr, *, use_cache=True):
        return 7

    async def query(module, storage, params=None, block_hash=None):
        assert (module, storage) == ("PqKeys", "PqCommitmentOf")
        return {"alg": "MlDsa65", "hash": "0x" + "aa" * 32}

    async def sign_without_nonce(call, kp, *, nonce, era=None, signature=None, **kwargs):
        seen.append((kp.crypto_type, len(signature)))
        return SimpleNamespace(data=b"\x01" * 100)

    async def compose_call(*args, **kwargs):
        return b"outer-call"

    async def rpc_request(*args, **kwargs):
        return "0x00"

    async def codec_at(_block):
        return "codec"

    conn._nonces = SimpleNamespace(next_for=next_for)
    conn.query = query
    conn.sign_without_nonce_tracking = sign_without_nonce
    conn.compose_call = compose_call
    conn._session = SimpleNamespace(request=rpc_request)
    conn._runtimes = SimpleNamespace(codec_at=codec_at)
    from bittensor._transport import interface

    orig_decode = interface.decode_runtime_api_result
    interface.decode_runtime_api_result = lambda *args: {"partial_fee": 1}
    try:
        asyncio.run(conn.get_shielded_payment_info(b"inner-call", ml_kp, period=8))
    finally:
        interface.decode_runtime_api_result = orig_decode
    assert seen == [(3, 32 + 3309), (5, 32 + 1954 + 3311)]
    assert ml_kp.crypto_type == 3

    # Active P-384 rolling accounts quote v4 (177B) for both inner and outer shielded envelopes.
    seen.clear()
    rolling_kp = SimpleNamespace(
        is_pq_migration=True,
        is_p384_rolling=True,
        scheme="p384-rolling",
        crypto_type=4,
        public_key=address,
        ss58_address=ss58,
    )

    async def rolling_query(pallet, storage, params, block_hash=None):
        if storage == "PqCommitmentOf":
            return {"alg": "P384Rolling", "hash": "0x" + "11" * 32}
        return None

    conn.query = rolling_query
    interface.decode_runtime_api_result = lambda *args: {"partial_fee": 1}
    try:
        asyncio.run(conn.get_shielded_payment_info(b"inner-call", rolling_kp, period=8))
    finally:
        interface.decode_runtime_api_result = orig_decode
    assert seen == [(4, 49 + 96 + 32), (4, 49 + 96 + 32)]


def test_shield_prepare_splits_unrevealed_mldsa_into_non_mutating_v3_inner_and_v5_outer(
    monkeypatch,
):
    import asyncio

    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([5]) * 32)
    address = bytes([9]) * 32
    wallet = SimpleNamespace(coldkeypub=SimpleNamespace(ss58_address=ss58_encode(address)))
    monkeypatch.setattr(pq, "wallet_scheme", lambda _w: "ml-dsa-65")
    signer = pq.PqMigrationSigner(wallet, password="unused")
    monkeypatch.setattr(pq, "unlock_pq_signer", lambda *a, **kw: key.signer(address))

    commit_hex = pq.commitment(bytes(key.public_key), "MlDsa65")

    class Substrate:
        async def query(self, pallet, storage, params):
            return {"alg": "MlDsa65", "hash": "0x" + commit_hex}

    inner, outer = asyncio.run(pq.prepare_shielded_pq_signers(Substrate(), signer))
    assert inner.crypto_type == 3 and not inner.is_pq_commitment_reveal
    assert outer.crypto_type == 5 and outer.is_pq_commitment_reveal
    # Original signer state must not have been mutated.
    assert signer.crypto_type == 3
    assert not getattr(signer, "is_pq_commitment_reveal", False)
    assert len(inner.sign(b"inner")) == 32 + 3309
    assert len(outer.sign(b"outer")) == 32 + 1954 + 3311


def test_unsigned_extrinsic_from_dict_rejects_private_routing_fields():
    address = bytes([9]) * 32
    codec = SimpleNamespace(
        spec_version=1,
        transaction_version=1,
        extrinsic_version=4,
        signature_payload_parts=lambda *a, **kw: (b"call", b"ext", b"signed"),
        call_data=lambda value: value,
        signed_extension_identifiers=lambda: [],
    )
    unsigned = ex.prepare_extrinsic(
        codec,
        b"call",
        address=ss58_encode(address),
        public_key=address,
        crypto_type=1,
        era="00",
        nonce=0,
        genesis_hash="0x" + "08" * 32,
        era_block_hash="0x" + "08" * 32,
    )
    payload = unsigned.to_dict()
    payload["_pq_migration"] = True
    with pytest.raises(ValueError, match="private routing"):
        ex.UnsignedExtrinsic.from_dict(payload)


def test_keypair_class_supports_p384_rolling_and_pq_status_checks(tmp_path, monkeypatch):
    import asyncio

    from bittensor.cli.commands import wallet as wallet_commands

    assert pq.keypair_class("p384-rolling") is bittensor_core.PqMigrationKeypair

    # Freshly committed ML-DSA wallet matches on-chain PqCommitmentOf (#33).
    source = Wallet("source", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([7]) * 32)
    pq_wallet = Wallet("pq", path=str(tmp_path))
    pq.save_wallet(key, source, pq_wallet, "local-test-password", pq_key_type="ml-dsa-65")
    address = source.coldkeypub.ss58_address
    commit_hex = "0x" + pq.commitment(bytes(key.public_key), "MlDsa65")

    output = SimpleNamespace(detail=Mock(), error=Mock())
    app_ctx = SimpleNamespace(
        wallet=lambda: pq_wallet,
        resolve_address=lambda *args: args[1] or address,
        run=lambda callback: asyncio.run(callback(SimpleNamespace(query=Mock()))),
        output=output,
    )

    async def gather_committed(*queries):
        return None, {"alg": "MlDsa65", "hash": commit_hex}, False

    monkeypatch.setattr(wallet_commands, "ctx_of", lambda ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *args, **kwargs: None)
    monkeypatch.setattr(wallet_commands.asyncio, "gather", gather_committed)
    wallet_commands.pq_status(SimpleNamespace(obj=app_ctx), address=None)
    fields = output.detail.call_args.args[1]
    assert fields["scheme"] == "ml-dsa-65"
    assert fields["local_pq_wallet"] is True
    assert fields["local_wallet_match"] is True
    assert fields["pq_fingerprint"] == pq.fingerprint(bytes(key.public_key))

    # Querying a DIFFERENT --address must not match the default local wallet.
    other_address = ss58_encode(bytes([42]) * 32)
    wallet_commands.pq_status(SimpleNamespace(obj=app_ctx), address=other_address)
    other_fields = output.detail.call_args.args[1]
    assert other_fields["local_pq_wallet"] is False
    assert other_fields["local_wallet_match"] is False

    # Watch-only PQ wallet (missing secret coldkey file) must report local_pq_wallet=False.
    Path(pq_wallet.coldkey_file.path).unlink()
    wallet_commands.pq_status(SimpleNamespace(obj=app_ctx), address=None)
    watch_fields = output.detail.call_args.args[1]
    assert watch_fields["local_pq_wallet"] is False
    assert watch_fields["local_wallet_match"] is False


def test_wallet_migrate_rejects_unsupported_tx_flags_and_aliasing(tmp_path):
    source = Wallet("same", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )
    # Aliasing source and destination must be rejected with exit code 2 (#27).
    alias = CliRunner().invoke(
        app,
        [
            "--yes",
            "--wallet-path",
            str(tmp_path),
            "--wallet",
            "same",
            "wallet",
            "migrate",
            "--pq-wallet-name",
            "same",
            "--overwrite",
        ],
    )
    assert alias.exit_code == 2
    assert "distinct" in alias.output

    # Unsupported tx flags must fail upfront with exit code 2 (#78).
    for flag in (
        ("--proxy-for", source.coldkeypub.ss58_address),
        ("--mev-shield",),
        ("--signer", "ledger"),
    ):
        res = CliRunner().invoke(
            app,
            [
                "--yes",
                "--wallet-path",
                str(tmp_path),
                "--wallet",
                "same",
                *flag,
                "wallet",
                "migrate",
                "--pq-wallet-name",
                "other",
            ],
        )
        assert res.exit_code == 2, f"{flag}: {res.output}"

    # --generate-pq refuses overwriting an existing candidate PQ wallet (#44).
    existing = Wallet("cand", path=str(tmp_path))
    existing.regenerate_coldkey(
        seed=bytes([8]) * 32, use_password=False, suppress=True, overwrite=True
    )
    gen_overwrite = CliRunner().invoke(
        app,
        [
            "--yes",
            "--wallet-path",
            str(tmp_path),
            "--wallet",
            "same",
            "wallet",
            "migrate",
            "--pq-wallet-name",
            "cand",
            "--generate-pq",
            "--overwrite",
        ],
    )
    assert gen_overwrite.exit_code == 2
    assert "--generate-pq" in gen_overwrite.output


def test_wallet_migrate_dry_run_and_frozen_error_message(tmp_path, monkeypatch):
    import typer

    from bittensor.cli.commands import wallet as wallet_commands

    source = Wallet("src", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )

    output = SimpleNamespace(detail=Mock(), error=Mock(), alert=Mock(), json_mode=False)
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        dry_run=True,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(side_effect=AssertionError("confirm must not run on dry_run")),
        run=lambda cb: (None, None, None, False, None, None),
        output=output,
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **kw: None)
    wallet_commands.migrate_wallet(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="dry-dest",
        migration_type="p384-rolling",
        seed_stdin=False,
        generate_pq=False,
        zk=False,
        ledger=False,
        address=None,
        derivation_path="m/44'/354'/0'/0'/0'",
        mnemonic_stdin=False,
        passphrase_stdin=False,
        overwrite=False,
    )
    assert output.detail.call_args.args[1]["dry_run"] is True
    assert not (tmp_path / "dry-dest").exists()

    # Frozen error must keep "EC binding is frozen" and point to --zk / --ledger (#115).
    app_ctx.dry_run = False
    app_ctx.run = lambda cb: (None, None, None, True, None, None)
    with pytest.raises(typer.Exit):
        wallet_commands.migrate_wallet(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="frozen-dest",
            migration_type="ml-dsa-65",
            seed_stdin=False,
            generate_pq=False,
            zk=False,
            ledger=False,
            address=None,
            derivation_path="m/44'/354'/0'/0'/0'",
            mnemonic_stdin=False,
            passphrase_stdin=False,
            overwrite=False,
        )
    err_args, err_kwargs = output.error.call_args
    assert "EC binding is frozen" in err_args[0]
    assert "--zk" in err_kwargs.get("help", "")
    assert "--ledger" in err_kwargs.get("help", "")

    # SLH freeze guidance points to --zk / --ledger with ml-dsa-65 or slh-dsa-shake-128s
    # and references root governance recovery (`btcli wallet recover-pq`) for lost seeds.
    with pytest.raises(typer.Exit):
        wallet_commands.migrate_wallet(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="frozen-slh",
            migration_type="slh-dsa-shake-128s",
            seed_stdin=False,
            generate_pq=False,
            zk=False,
            ledger=False,
            address=None,
            derivation_path="m/44'/354'/0'/0'/0'",
            mnemonic_stdin=False,
            passphrase_stdin=False,
            overwrite=False,
        )
    slh_help = output.error.call_args[1].get("help", "")
    assert "--zk" in slh_help
    assert "slh-dsa-shake-128s" in slh_help
    assert "btcli wallet recover-pq" in slh_help

    # --generate-pq freeze guidance must reject proof migration combination and point
    # seedless accounts to root governance recovery (`btcli wallet recover-pq`).
    with pytest.raises(typer.Exit):
        wallet_commands.migrate_wallet(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="frozen-gen",
            migration_type="ml-dsa-65",
            seed_stdin=False,
            generate_pq=True,
            zk=False,
            ledger=False,
            address=None,
            derivation_path="m/44'/354'/0'/0'/0'",
            mnemonic_stdin=False,
            passphrase_stdin=False,
            overwrite=False,
        )
    gen_help = output.error.call_args[1].get("help", "")
    assert "cannot be combined with --generate-pq" in gen_help
    assert "btcli wallet recover-pq" in gen_help

    # Combined --type slh-dsa-shake-128s --generate-pq guidance points away from --generate-pq
    # and references root governance recovery (`btcli wallet recover-pq`).
    with pytest.raises(typer.Exit):
        wallet_commands.migrate_wallet(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="frozen-slh-gen",
            migration_type="slh-dsa-shake-128s",
            seed_stdin=False,
            generate_pq=True,
            zk=False,
            ledger=False,
            address=None,
            derivation_path="m/44'/354'/0'/0'/0'",
            mnemonic_stdin=False,
            passphrase_stdin=False,
            overwrite=False,
        )
    slh_gen_help = output.error.call_args[1].get("help", "")
    assert "without --generate-pq" in slh_gen_help
    assert "btcli wallet recover-pq" in slh_gen_help


def test_wallet_migrate_rejects_unfinalized_best_block_binding(tmp_path, monkeypatch):
    import asyncio

    import typer

    from bittensor.cli.commands import wallet as wallet_commands

    source = Wallet("src", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([7]) * 32, use_password=False, suppress=True, overwrite=True
    )

    class Raw:
        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args=None, block_hash=None):
            if storage == "EcFrozen":
                return False
            if block_hash is not None:
                return None
            return (
                {"alg": "MlDsa65", "hash": "0x" + "11" * 32}
                if storage == "PqCommitmentOf"
                else None
            )

    client = SimpleNamespace(_substrate=SimpleNamespace(raw=Raw()))
    output = SimpleNamespace(detail=Mock(), error=Mock(), alert=Mock(), json_mode=False)
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        dry_run=False,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(),
        run=lambda cb: asyncio.run(cb(client)),
        output=output,
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **kw: None)
    with pytest.raises(typer.Exit):
        wallet_commands.migrate_wallet(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="unfin-dest",
            migration_type="ml-dsa-65",
            seed_stdin=False,
            generate_pq=False,
            zk=False,
            ledger=False,
            address=None,
            derivation_path="m/44'/354'/0'/0'/0'",
            mnemonic_stdin=False,
            passphrase_stdin=False,
            overwrite=False,
        )
    assert "unfinalized" in output.error.call_args[0][0]


def test_ml_dsa_44_wire_shape_attach_and_fee_placeholder(tmp_path, monkeypatch):
    from bittensor._transport.interface import _fee_placeholder_signature
    from bittensor.sp_core import is_hashed_account_key

    address = bytes([7]) * 32
    keypair = bittensor_core.MlDsa44PqMigrationKeypair.from_mini_secret(address)
    assert len(bytes(keypair.public_key)) == 1312
    signer = keypair.signer(address)
    assert signer.signature_version == 8
    assert bittensor_core.PQ_ML_DSA_44_SIGNATURE_VERSION == 8
    payload = b"ml-dsa-44 wire test"
    signature = bytes(signer.sign(payload))
    assert signature[:32] == address
    assert len(signature) == 32 + 2420
    assert bittensor_core.verify_ml_dsa_44_pq_transaction(
        bytes(keypair.public_key), payload, signature[32:]
    )
    assert not bittensor_core.verify_ml_dsa_44_pq_transaction(
        bytes(keypair.public_key), b"tampered", signature[32:]
    )

    source = Wallet("sudo-src", path=str(tmp_path))
    source.regenerate_coldkey(seed=address, use_password=False, suppress=True, overwrite=True)
    dest = Wallet("sudo-pq44", path=str(tmp_path))
    pq.save_wallet(keypair, source, dest, "local-pw", pq_key_type="ml-dsa-44")
    pq_signer = pq.PqMigrationSigner(dest, password="local-pw")
    assert pq_signer.scheme == "ml-dsa-44"
    assert pq_signer.crypto_type == 8
    assert not is_hashed_account_key(pq_signer)
    assert not wallets.requires_registration(pq_signer)
    placeholder = _fee_placeholder_signature(pq_signer)
    assert len(placeholder) == 32 + 2420
    assert placeholder[:32] == bytes(bittensor_core.ss58_decode(source.coldkeypub.ss58_address))

    parts = (b"call", bytes([1]) * 16, bytes([2]) * 32)
    codec = SimpleNamespace(
        spec_version=1,
        transaction_version=1,
        extrinsic_version=4,
        signature_payload_parts=lambda *a, **k: parts,
        call_data=lambda value: value,
        signed_extension_identifiers=lambda: [],
    )
    unsigned = ex.prepare_extrinsic(
        codec,
        b"call",
        address=ss58_encode(address),
        public_key=address,
        crypto_type=8,
        _pq_migration=True,
        era="00",
        nonce=0,
        genesis_hash="0x" + "08" * 32,
        era_block_hash="0x" + "08" * 32,
    )
    encoded = Mock(return_value=(b"signed-44", b"hash-44"))
    monkeypatch.setattr(codec, "encode_ml_dsa_44_pq_migration_extrinsic", encoded, raising=False)
    ex.attach_signature(codec, unsigned, signature)
    assert encoded.call_args.kwargs["signature"] == signature[32:]
    assert encoded.call_args.kwargs["public_key"] == address


def test_migrated_v1_rotating_wallet_roundtrip_and_snapshot_bypass(tmp_path):
    import asyncio

    from bittensor._transport.interface import SubstrateConnection, SubstrateRequestException

    classical = bytes([0x42]) * 32
    classical_ss58 = ss58_encode(classical)
    for cli_scheme, crypto_type in (
        ("hashed-sr25519", wallets.CRYPTO_HASHED),
        ("hashed-ed25519", wallets.CRYPTO_HASHED_ED25519),
    ):
        seed = bytes(bittensor_core.derive_hashed_v1_migration_seed(bytes([0x11]) * 32))
        kp = bittensor_core.Keypair.from_migrated_seed(seed, classical, crypto_type)
        assert kp.ss58_address == classical_ss58
        assert bytes(kp.hashed_descriptor)[:2] == (
            b"\x01\x01" if cli_scheme == "hashed-sr25519" else b"\x01\x03"
        )
        dest = Wallet(f"v1-{cli_scheme}", path=str(tmp_path))
        pq.save_migrated_rotating_wallet(kp, dest, "pw123", overwrite=True)
        reloaded = Wallet(f"v1-{cli_scheme}", path=str(tmp_path))
        assert reloaded.coldkeypub.ss58_address == classical_ss58
        assert reloaded.coldkeypub.crypto_type == crypto_type
        assert bytes(reloaded.coldkeypub.hashed_descriptor) == bytes(kp.hashed_descriptor)
        unlocked = reloaded.get_coldkey("pw123")
        assert unlocked.ss58_address == classical_ss58
        assert bytes(unlocked.hashed_descriptor) == bytes(kp.hashed_descriptor)

    # _hashed_snapshot_at permits V1 rotating signing when HashedAccountsEnabled is False
    # strictly if PqKeys.MigratedAccounts contains the account (not merely when EcFrozen is True).
    kp = bittensor_core.Keypair.from_migrated_seed(
        bytes([0x22]) * 32, classical, wallets.CRYPTO_HASHED
    )
    desc = bytes(kp.hashed_descriptor)

    def make_conn(*, ec_frozen: bool, migrated: bool):
        conn = object.__new__(SubstrateConnection)
        fake_codec = SimpleNamespace(
            constant=lambda p, c: 1 if (p, c) == ("HashedAccounts", "RegistrationDeposit") else None
        )

        async def codec_at(_bh):
            return fake_codec

        async def sudo_override(*a, **k):
            return None

        async def query(pallet, storage, params=None, block_hash=None):
            if (pallet, storage) == ("AdminUtils", "HashedAccountsEnabled"):
                return False
            if (pallet, storage) == ("PqKeys", "EcFrozen"):
                return ec_frozen
            if (pallet, storage) == ("PqKeys", "MigratedAccounts"):
                return () if migrated else None
            if (pallet, storage) == ("HashedAccounts", "Accounts"):
                return {
                    "descriptor": {
                        "version": 1,
                        "scheme": "Sr25519",
                        "initial_commitment": desc[2:],
                    },
                    "generation": 0,
                    "commitment": desc[2:],
                }
            if (pallet, storage) == ("System", "Account"):
                return {"nonce": 3}
            return None

        conn._runtimes = SimpleNamespace(codec_at=codec_at)
        conn._sudo_override_mode_at = sudo_override

        async def storage_exists(pallet, storage, args, *, block_hash):
            assert (pallet, storage, args) == ("PqKeys", "MigratedAccounts", [kp.ss58_address])
            return migrated

        conn.query = query
        conn.storage_exists = storage_exists
        return conn

    snap_migrated = asyncio.run(
        make_conn(ec_frozen=True, migrated=True)._hashed_snapshot_at(kp, "0x" + "aa" * 32)
    )
    assert snap_migrated.nonce == 3 and snap_migrated.generation == 0
    registered = asyncio.run(
        make_conn(ec_frozen=True, migrated=False)._hashed_snapshot_at(kp, "0x" + "aa" * 32)
    )
    assert registered == snap_migrated
    thawed_migrated = asyncio.run(
        make_conn(ec_frozen=False, migrated=True)._hashed_snapshot_at(kp, "0x" + "aa" * 32)
    )
    assert thawed_migrated == snap_migrated
    with pytest.raises(SubstrateRequestException, match="not enabled"):
        asyncio.run(
            make_conn(ec_frozen=False, migrated=False)._hashed_snapshot_at(kp, "0x" + "aa" * 32)
        )


def test_bind_sudo_pq_command_binds_ml_dsa_44_and_rejects_non_sudo(tmp_path, monkeypatch):
    import asyncio

    import typer

    from bittensor.cli.commands import wallet as wallet_commands

    sudo_wallet = Wallet("sudo-src", path=str(tmp_path))
    sudo_wallet.regenerate_coldkey(
        seed=bytes([3]) * 32, use_password=False, suppress=True, overwrite=True
    )
    sudo_ss58 = sudo_wallet.coldkeypub.ss58_address
    genesis_hex = "0x" + "44" * 32
    submitted = []

    class FakeClient:
        def __init__(self, *, sudo_key: str):
            self.sudo_key = sudo_key
            self.bound_pub: bytes | None = None
            self._substrate = SimpleNamespace(raw=SimpleNamespace(genesis_hash=self._genesis))

        async def _genesis(self):
            return genesis_hex

        async def query(self, spec, args=None, *, block_hash=None):
            name = spec.name if hasattr(spec, "name") else spec[1]
            if name == "Key":
                return self.sudo_key
            if name == "PqKeyOf":
                return {"scheme": "MlDsa44", "public": self.bound_pub} if self.bound_pub else None
            return None

        async def compose(self, call):
            self.bound_pub = call.params["pq_public"]
            return SimpleNamespace(call=call, data=b"\x22\x0f")

        async def submit_call(self, call, signer, **kwargs):
            submitted.append((call, kwargs))
            return SimpleNamespace(block_hash="0x" + "ee" * 32, raise_for_failure=lambda: None)

    output = SimpleNamespace(detail=Mock(), error=Mock(), alert=Mock(), json_mode=False)
    wrong_client = FakeClient(sudo_key=ss58_encode(bytes([0x99]) * 32))
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: sudo_wallet,
        dry_run=False,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(),
        output=output,
        run=lambda cb: asyncio.run(cb(wrong_client)),
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **k: None)
    monkeypatch.setattr(wallet_commands.wallets, "resolve_wallet_password", lambda *a, **k: "pw123")

    with pytest.raises(typer.Exit) as exc:
        wallet_commands.bind_sudo_pq(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="sudo-pq44-fail",
            migration_type="ml-dsa-44",
            generate_pq=True,
            overwrite=False,
        )
    assert exc.value.exit_code == 1
    assert "not the on-chain sudo key" in output.error.call_args.args[0]

    client = FakeClient(sudo_key=sudo_ss58)
    app_ctx.run = lambda cb: asyncio.run(cb(client))
    wallet_commands.bind_sudo_pq(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="sudo-pq44",
        migration_type="ml-dsa-44",
        generate_pq=False,
        overwrite=False,
    )
    assert len(submitted) == 1
    sudo_outer, submit_kwargs = submitted[0]
    assert (sudo_outer.module, sudo_outer.function) == ("Sudo", "sudo")
    inner = sudo_outer.params["call"].call
    assert (inner.module, inner.function) == ("PqKeys", "bind_sudo_pq_key")
    assert inner.params["scheme"] == "MlDsa44"
    assert len(inner.params["pq_public"]) == 1312
    assert len(inner.params["pq_signature"]) == 2420
    assert submit_kwargs["wait_for_finalization"] is True
    assert output.detail.call_args.args[1]["bound"] is True
    assert pq.wallet_scheme(Wallet("sudo-pq44", path=str(tmp_path))) == "ml-dsa-44"


def _mnemonic_cli_ctx(tmp_path, source, monkeypatch):
    from bittensor.cli.commands import wallet as wallet_commands

    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        dry_run=False,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(),
        output=Mock(),
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **k: None)
    monkeypatch.setattr(wallet_commands.wallets, "resolve_wallet_password", lambda *a, **k: "pw123")
    return app_ctx


def test_new_pq_and_regen_pq_round_trip_from_mnemonic(tmp_path, monkeypatch):
    import typer

    from bittensor.cli.commands import wallet as wallet_commands

    source = Wallet("sudo-src", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([3]) * 32, use_password=False, suppress=True, overwrite=True
    )
    app_ctx = _mnemonic_cli_ctx(tmp_path, source, monkeypatch)
    ctx = SimpleNamespace(obj=app_ctx)

    wallet_commands.new_pq(
        ctx, pq_wallet_name="mn-pq", migration_type="ml-dsa-44", overwrite=False
    )
    mnemonic = app_ctx.output.wallet_detail.call_args.kwargs["json_fields"]["mnemonic"]
    assert len(mnemonic.split()) == 24
    app_ctx.output.mnemonic.assert_called_once_with("PQ wallet", mnemonic)
    created = Wallet("mn-pq", path=str(tmp_path))
    assert pq.wallet_scheme(created) == "ml-dsa-44"
    assert created.coldkeypub.ss58_address == source.coldkeypub.ss58_address
    expected = bytes(bittensor_core.MlDsa44PqMigrationKeypair.from_mnemonic(mnemonic).public_key)
    assert bytes(pq.load_wallet_key(created, "pw123").public_key) == expected

    wallet_commands.regen_pq(
        ctx,
        pq_wallet_name="mn-pq-restored",
        mnemonic=mnemonic,
        migration_type="ml-dsa-44",
        overwrite=False,
    )
    restored = Wallet("mn-pq-restored", path=str(tmp_path))
    assert pq.wallet_pq_public_key(restored) == pq.wallet_pq_public_key(created) == expected
    assert bytes(pq.load_wallet_key(restored, "pw123").public_key) == expected

    with pytest.raises(typer.Exit) as exists:
        wallet_commands.regen_pq(
            ctx,
            pq_wallet_name="mn-pq-restored",
            mnemonic=mnemonic,
            migration_type="ml-dsa-44",
            overwrite=False,
        )
    assert exists.value.exit_code == 1
    with pytest.raises(typer.Exit) as invalid:
        wallet_commands.regen_pq(
            ctx,
            pq_wallet_name="mn-pq-bad",
            mnemonic="not a valid mnemonic",
            migration_type="ml-dsa-44",
            overwrite=False,
        )
    assert invalid.value.exit_code == 1
    assert "invalid mnemonic" in app_ctx.output.error.call_args.args[0]


def test_bind_sudo_pq_use_existing_binds_the_stored_key_without_rewriting_it(
    tmp_path, monkeypatch
):
    import asyncio

    import typer

    from bittensor.cli.commands import wallet as wallet_commands

    sudo_wallet = Wallet("sudo-src", path=str(tmp_path))
    sudo_wallet.regenerate_coldkey(
        seed=bytes([3]) * 32, use_password=False, suppress=True, overwrite=True
    )
    sudo_ss58 = sudo_wallet.coldkeypub.ss58_address
    held = bittensor_core.MlDsa44PqMigrationKeypair.from_mnemonic(
        bittensor_core.Keypair.generate_mnemonic(24)
    )
    held_pub = bytes(held.public_key)
    dest = Wallet("held-pq", path=str(tmp_path))
    pq.save_wallet(held, sudo_wallet, dest, "pw123", pq_key_type="ml-dsa-44")
    paths = [Path(item.path) for item in pq._role_files(dest)]
    previous = [path.read_bytes() for path in paths]

    state = {"bound": None, "submitted": []}

    class FakeClient:
        _substrate = SimpleNamespace(raw=SimpleNamespace(genesis_hash=None))

        def __init__(self):
            async def genesis():
                return "0x" + "44" * 32

            self._substrate.raw.genesis_hash = genesis

        async def query(self, spec, args=None, *, block_hash=None):
            name = spec.name if hasattr(spec, "name") else spec[1]
            if name == "Key":
                return sudo_ss58
            if name == "PqKeyOf" and state["bound"]:
                return {"scheme": "MlDsa44", "public": state["bound"]}
            return None

        async def compose(self, call):
            state["bound"] = call.params["pq_public"]
            return SimpleNamespace(call=call, data=b"\x22\x0f")

        async def submit_call(self, call, signer, **kwargs):
            state["submitted"].append(call)
            return SimpleNamespace(block_hash="0x" + "ee" * 32, raise_for_failure=lambda: None)

    client = FakeClient()
    app_ctx = _mnemonic_cli_ctx(tmp_path, sudo_wallet, monkeypatch)
    app_ctx.run = lambda cb: asyncio.run(cb(client))
    ctx = SimpleNamespace(obj=app_ctx)

    with pytest.raises(typer.Exit) as conflict:
        wallet_commands.bind_sudo_pq(
            ctx,
            pq_wallet_name="held-pq",
            migration_type="ml-dsa-44",
            generate_pq=True,
            overwrite=True,
            use_existing=True,
        )
    assert conflict.value.exit_code == 2
    with pytest.raises(typer.Exit) as missing:
        wallet_commands.bind_sudo_pq(
            ctx,
            pq_wallet_name="no-such-pq",
            migration_type="ml-dsa-44",
            generate_pq=True,
            overwrite=False,
            use_existing=True,
        )
    assert missing.value.exit_code == 1
    assert not state["submitted"]

    wallet_commands.bind_sudo_pq(
        ctx,
        pq_wallet_name="held-pq",
        migration_type="ml-dsa-65",
        generate_pq=True,
        overwrite=False,
        use_existing=True,
    )
    (outer,) = state["submitted"]
    inner = outer.params["call"].call
    assert (inner.module, inner.function) == ("PqKeys", "bind_sudo_pq_key")
    assert inner.params["scheme"] == "MlDsa44"
    assert inner.params["pq_public"] == held_pub
    assert app_ctx.output.detail.call_args.args[1]["bound"] is True
    assert [path.read_bytes() for path in paths] == previous
    assert not list(tmp_path.glob("held-pq-pending-*"))


def test_evm_authorized_wallet_accepts_migrated_v1_rotating_wallet(tmp_path, monkeypatch):
    import asyncio

    from bittensor.cli.commands.evm import pq as evm_pq
    from bittensor.signing import WalletSigner

    h160_bytes = bytes([0x5A]) * 20
    h160_hex = "0x" + h160_bytes.hex()
    mapped = bytes(bittensor_core.evm_mapped_account(h160_bytes))
    mapped_ss58 = ss58_encode(mapped)
    rot_seed = bytes(bittensor_core.derive_hashed_v1_migration_seed(bytes([0x33]) * 32))
    rot_kp = bittensor_core.Keypair.from_migrated_seed(rot_seed, mapped, wallets.CRYPTO_HASHED)
    desc_bytes = bytes(rot_kp.hashed_descriptor)

    dest = Wallet("evm-v1", path=str(tmp_path))
    pq.save_migrated_rotating_wallet(
        rot_kp,
        dest,
        "evm-pw",
        overwrite=True,
        extra_public_metadata={"h160": h160_hex, "evmEnforcement": True},
    )

    class FakeClient:
        async def query(self, spec, args=None):
            if spec == ("PqKeys", "MigratedH160"):
                return mapped_ss58
            if spec == ("PqKeys", "MigratedAccounts"):
                return ()
            if spec == ("HashedAccounts", "Accounts"):
                return {
                    "descriptor": pq.rotating_descriptor_dict(desc_bytes),
                    "generation": 0,
                    "commitment": desc_bytes[2:],
                }
            return None

    monkeypatch.setattr(evm_pq, "_password", lambda *_a, **_k: "evm-pw")
    app_ctx = SimpleNamespace(wallet_path=str(tmp_path))
    signer, ret_mapped, ret_h160 = asyncio.run(
        evm_pq._authorized_wallet(FakeClient(), app_ctx, "evm-v1", False)
    )
    assert isinstance(signer, WalletSigner)
    assert ret_mapped == mapped
    assert ret_h160 == h160_hex


# PROTECTED_REGRESSION: a rejected Sudo binding must preserve the operator's only signing key.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_rejected_sudo_rebind_preserves_the_active_keyfiles(tmp_path, monkeypatch):
    import asyncio
    from unittest.mock import AsyncMock

    import typer

    from bittensor.cli.commands import wallet as commands

    source = Wallet("sudo", path=str(tmp_path))
    source.regenerate_coldkey(seed=bytes([3]) * 32, use_password=False, suppress=True)
    dest = Wallet("active", path=str(tmp_path))
    old_key = pq.keypair_class("ml-dsa-44").generate()
    pq.save_wallet(old_key, source, dest, "password", pq_key_type="ml-dsa-44")
    paths = [Path(item.path) for item in pq._role_files(dest, "coldkey")]
    previous = [path.read_bytes() for path in paths]
    client = SimpleNamespace(
        query=AsyncMock(return_value=source.coldkeypub.ss58_address),
        _substrate=SimpleNamespace(
            raw=SimpleNamespace(genesis_hash=AsyncMock(return_value="0x" + "11" * 32))
        ),
        compose=AsyncMock(return_value=b"call"),
        submit_call=AsyncMock(side_effect=ValueError("rejected")),
    )
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        dry_run=False,
        output=Mock(),
        confirm=Mock(),
        run=lambda callback: asyncio.run(callback(client)),
    )
    monkeypatch.setattr(commands, "confirm_wallet", lambda *args, **kwargs: None)
    monkeypatch.setattr(commands, "_unlock_options", lambda ctx: {})
    monkeypatch.setattr(wallets, "resolve_wallet_password", lambda *args, **kwargs: "password")
    with pytest.raises(typer.Exit):
        commands.bind_sudo_pq(SimpleNamespace(obj=app_ctx), "active", "ml-dsa-44", False, True)
    client.submit_call.assert_awaited_once()
    assert [path.read_bytes() for path in paths] == previous
    assert len(list(tmp_path.glob("active-pending-*/coldkey"))) == 1


def test_rolling_retry_checks_previous_index_before_forward_scan():
    expected = bytes([8]) * 32
    source = SimpleNamespace(recover_p384_rolling=Mock(side_effect=[None, ("key", 7)]))
    assert pq.recover_rolling_keypair(source, expected, start_hint=8) == ("key", 7)
    assert [call.args for call in source.recover_p384_rolling.call_args_list] == [
        (expected, 8, 1),
        (expected, 7, 1),
    ]


def test_cli_recovers_existing_slh_key_offline(tmp_path, monkeypatch):
    source = Wallet("source", path=str(tmp_path))
    mini = bytes([5]) * 32
    source.regenerate_coldkey(seed=mini, use_password=False, suppress=True)
    key = pq.substrate_base_migration_key(mini, "slh-dsa-shake-128s")
    monkeypatch.setattr(wallets, "resolve_wallet_password", lambda *args, **kwargs: "password")
    args = [
        "--yes",
        "--wallet-path",
        str(tmp_path),
        "--wallet",
        "source",
        "wallet",
        "migrate",
        "--pq-wallet-name",
        "recovered",
        "--zk",
        "--type",
        "slh-dsa-shake-128s",
        "--recover-slh-public",
    ]
    runner = CliRunner()
    bad = runner.invoke(app, [*args, "00" * 32])
    assert bad.exit_code != 0
    assert not (tmp_path / "recovered" / "coldkey").exists()
    result = runner.invoke(app, [*args, bytes(key.public_key).hex()])
    assert result.exit_code == 0, result.output
    assert pq.wallet_scheme(Wallet("recovered", path=str(tmp_path))) == "slh-dsa-shake-128s"


def test_default_sudo_signer_is_distinct_from_fixed_mldsa65(tmp_path):
    from bittensor.signing import resolve_signer
    from bittensor.sp_core import is_stateless_mldsa, is_stateless_pq

    source = Wallet("source", path=str(tmp_path))
    source.regenerate_coldkey(seed=bytes([3]) * 32, use_password=False, suppress=True)
    destination = Wallet("sudo44", path=str(tmp_path))
    key = pq.keypair_class("ml-dsa-44").generate()
    pq.save_wallet(key, source, destination, "password", pq_key_type="ml-dsa-44")
    signer = resolve_signer(destination, password="password")
    fixed = SimpleNamespace(crypto_type=8)
    assert signer.crypto_type == fixed.crypto_type
    assert is_stateless_pq(fixed) and is_stateless_mldsa(fixed)
    assert not is_stateless_pq(signer) and not is_stateless_mldsa(signer)


def test_pre_freeze_mldsa44_binding_uses_chain_genesis(tmp_path, monkeypatch):
    import asyncio
    from unittest.mock import AsyncMock

    from bittensor.cli.commands import wallet as commands

    source = Wallet("source", path=str(tmp_path))
    mini = bytes([23]) * 32
    source.regenerate_coldkey(seed=mini, use_password=False, suppress=True)
    expected_key = pq.keypair_class("ml-dsa-44").from_mini_secret(mini)
    receipt = SimpleNamespace(raise_for_failure=lambda: None, block_hash="finalized")
    raw = SimpleNamespace(
        query=AsyncMock(return_value=None), genesis_hash=AsyncMock(return_value="0x" + "1a" * 32)
    )
    client = SimpleNamespace(
        _substrate=SimpleNamespace(raw=raw),
        submit_call=AsyncMock(return_value=receipt),
        query=AsyncMock(
            return_value={"public": bytes(expected_key.public_key), "scheme": "MlDsa44"}
        ),
    )
    ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        dry_run=False,
        output=Mock(),
        confirm=Mock(),
        run=lambda callback: asyncio.run(callback(client)),
    )
    monkeypatch.setattr(commands, "ctx_of", lambda _: ctx)
    monkeypatch.setattr(commands, "_unlock_options", lambda _: {})
    monkeypatch.setattr(commands, "confirm_wallet", lambda *args, **kwargs: None)
    monkeypatch.setattr(wallets, "resolve_wallet_password", lambda *args, **kwargs: "password")
    result = CliRunner().invoke(
        app, ["--yes", "wallet", "migrate", "--pq-wallet-name", "dest", "--type", "ml-dsa-44"]
    )
    assert result.exit_code == 0, result.exception
    raw.genesis_hash.assert_awaited_once()
    call = client.submit_call.await_args.args[0]
    assert call.function == "bind_with_ec_signature"
    assert call.params["scheme"] == "MlDsa44"
    assert len(call.params["pq_signature"]) == 2420
    assert pq.wallet_scheme(Wallet("dest", path=str(tmp_path))) == "ml-dsa-44"


def test_pq_status_prefers_recovered_pq_binding_over_defunct_v1_migration(tmp_path, monkeypatch):
    import asyncio

    import bittensor_core
    from typer.testing import CliRunner

    from bittensor import seed_migration
    from bittensor.cli.commands import wallet as commands
    from bittensor.cli.main import app
    from bittensor.sp_core import ss58_encode

    source = Wallet("v1-src", path=str(tmp_path))
    mini = bytes([0x55]) * 32
    source.regenerate_coldkey(seed=mini, use_password=False, suppress=True)
    address = source.coldkeypub.ss58_address
    account_bytes = bytes(source.coldkeypub.public_key)

    recovered_key = pq.keypair_class("ml-dsa-65").generate()
    recovered_pub = bytes(recovered_key.public_key)
    recovered_wallet = Wallet("v1-recovered", path=str(tmp_path))
    pq.save_wallet(recovered_key, source, recovered_wallet, "pw", pq_key_type="ml-dsa-65")

    rot_seed = bytes(bittensor_core.derive_hashed_v1_migration_seed(mini))
    rot_kp = bittensor_core.Keypair.from_migrated_seed(
        rot_seed, account_bytes, wallets.CRYPTO_HASHED
    )
    desc_bytes = bytes(rot_kp.hashed_descriptor)

    class _FakeNativeSubstrate:
        async def query(self, module, storage, params=None, **_kw):
            if (module, storage) == ("PqKeys", "PqKeyOf"):
                return {"scheme": "MlDsa65", "public": recovered_pub}
            if (module, storage) == ("PqKeys", "MigratedAccounts"):
                return ()
            if (module, storage) == ("HashedAccounts", "Accounts"):
                return {
                    "descriptor": pq.rotating_descriptor_dict(desc_bytes),
                    "generation": 2,
                }
            return None

    class _FakeClient:
        def __init__(self, raw):
            self._substrate = SimpleNamespace(raw=raw)

        async def query(self, item, params=None):
            return await self._substrate.raw.query(item.container, item.name, params)

    client = _FakeClient(_FakeNativeSubstrate())
    details: list[tuple[str, dict]] = []
    ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: recovered_wallet,
        resolve_address=lambda _field, explicit=None: explicit or address,
        dry_run=False,
        output=SimpleNamespace(detail=lambda title, fields: details.append((title, fields))),
        run=lambda callback: asyncio.run(callback(client)),
    )
    monkeypatch.setattr(commands, "ctx_of", lambda _: ctx)
    monkeypatch.setattr(commands, "_unlock_options", lambda _: {})
    monkeypatch.setattr(commands, "confirm_wallet", lambda *args, **kwargs: None)
    result = CliRunner().invoke(app, ["wallet", "pq-status"])
    assert result.exit_code == 0, result.exception
    assert len(details) == 1
    fields = details[0][1]
    assert fields["address"] == address
    assert fields["bound"] is True
    assert fields["migrated"] is False
    assert fields["scheme"] == "ml-dsa-65"
    assert fields["pq_fingerprint"] == pq.fingerprint(recovered_pub)
    assert fields["local_wallet_match"] is True
    assert fields["rotating_scheme"] is None
    assert fields["rotating_descriptor"] is None

    # EVM pq-status must also prefer PqKeyOfH160 / PqKeyOf over defunct V1 records.
    h160_bytes = bytes([0x66]) * 20
    h160_hex = "0x" + h160_bytes.hex()
    mapped_bytes = bytes(bittensor_core.evm_mapped_account(h160_bytes))
    mapped_ss58 = ss58_encode(mapped_bytes)
    evm_rot_kp = bittensor_core.Keypair.from_migrated_seed(
        rot_seed, mapped_bytes, wallets.CRYPTO_HASHED
    )
    evm_desc_bytes = bytes(evm_rot_kp.hashed_descriptor)

    class _FakeEvmSubstrate:
        async def query(self, module, storage, params=None, **_kw):
            if (module, storage) in (("PqKeys", "PqKeyOfH160"), ("PqKeys", "PqKeyOf")):
                return {"scheme": "MlDsa65", "public": recovered_pub}
            if (module, storage) == ("PqKeys", "MigratedH160"):
                return mapped_ss58
            if (module, storage) == ("PqKeys", "MigratedAccounts"):
                return ()
            if (module, storage) == ("HashedAccounts", "Accounts"):
                return {
                    "descriptor": pq.rotating_descriptor_dict(evm_desc_bytes),
                    "generation": 1,
                }
            return None

    evm_details: list[tuple[str, dict]] = []
    evm_client = SimpleNamespace(_substrate=SimpleNamespace(raw=_FakeEvmSubstrate()))
    evm_ctx = SimpleNamespace(
        output=SimpleNamespace(detail=lambda title, fields: evm_details.append((title, fields))),
        run=lambda callback: asyncio.run(callback(evm_client)),
    )
    seed_migration.h160_status(evm_ctx, h160_hex)
    assert len(evm_details) == 1
    evm_fields = evm_details[0][1]
    assert evm_fields["bound"] is True
    assert evm_fields["migrated"] is False
    assert evm_fields["scheme"] == "MlDsa65"
    assert evm_fields["pq_fingerprint"] == pq.fingerprint(recovered_pub)
    assert evm_fields["rotating_scheme"] is None
    assert evm_fields["rotating_descriptor"] is None
    assert "use PQ-signed evm_call" in evm_fields["note"]
    assert "HashedAccounts V1" not in evm_fields["note"]
