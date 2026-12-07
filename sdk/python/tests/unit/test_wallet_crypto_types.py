"""Key selection survives wallet creation, overrides, reload and recovery."""

from __future__ import annotations

import json
import sys
from contextlib import ExitStack
from unittest.mock import patch

import pytest
from rich.text import Text
from typer import rich_utils
from typer.testing import CliRunner

from bittensor import wallets
from bittensor.cli.main import app
from bittensor.cli.prompt import run_app
from bittensor.sp_core import (
    CRYPTO_ED25519,
    CRYPTO_HASHED,
    CRYPTO_HASHED_ED25519,
    CRYPTO_SR25519,
    FIXED_PQ_CRYPTO_TYPES,
    HASHED_CRYPTO_TYPES,
    PQ_CRYPTO_TYPES,
    REGISTERED_CRYPTO_TYPES,
    Keypair,
    serialized_keypair_to_keyfile_data,
    verify_mldsa_authorization,
)
from bittensor.wallet import Wallet


@pytest.fixture
def wallet_path(tmp_path, monkeypatch):
    path = tmp_path / "wallets"
    monkeypatch.setenv("BT_WALLET_PATH", str(path))
    monkeypatch.setenv("BT_WALLET", "schemes")
    monkeypatch.setenv("BT_HOTKEY", "default")
    monkeypatch.setenv("BT_NETWORK", "finney")
    monkeypatch.setenv("BTCLI_CONFIG", str(tmp_path / "config.json"))
    return path


def invoke(*args):
    # These tests isolate key selection and recovery. Registration consent is
    # exercised through the actual CLI in test_wallet_creation_registration_cli.
    with ExitStack() as stack:
        if args and args[0] in {"create", "new-coldkey", "new-hotkey"}:
            for helper in ("_prepare_hashed_creation", "_finish_hashed_creation"):
                stack.enter_context(
                    patch(f"bittensor.cli.commands.wallet.{helper}", return_value=None)
                )
        return CliRunner().invoke(app, ["--yes", "--json", "wallet", *args])


@pytest.mark.parametrize("force_terminal", [False, True])
@pytest.mark.parametrize(
    ("command", "option"),
    [
        ("create", "--crypto-type"),
        ("create", "--hotkey-crypto-type"),
        ("regen-coldkey", "--crypto-type"),
        ("regen-hotkey", "--crypto-type"),
        ("verify", "--crypto-type"),
    ],
)
def test_missing_crypto_type_lists_choices(
    wallet_path, monkeypatch, capsys, command, option, force_terminal
):
    monkeypatch.delenv("NO_COLOR", raising=False)
    monkeypatch.setenv("TERM", "xterm")
    monkeypatch.setattr(rich_utils, "FORCE_TERMINAL", force_terminal)
    monkeypatch.setattr(rich_utils, "MAX_WIDTH", 80)
    monkeypatch.setattr(sys, "argv", ["btcli", "wallet", command, option])
    with pytest.raises(SystemExit) as error:
        run_app(app)
    assert error.value.code == 2
    output = Text.from_ansi(capsys.readouterr().err).plain
    output = " ".join(output.replace("│", " ").split())
    assert "requires an argument" in output
    for choice in ("sr (sr25519)", "ed (ed25519)", "ms (ML-DSA-65)", "hashed"):
        assert choice in output
    assert not wallet_path.exists()


def test_missing_other_option_does_not_list_crypto_types(wallet_path, monkeypatch, capsys):
    monkeypatch.setattr(sys, "argv", ["btcli", "wallet", "create", "--n-words"])
    with pytest.raises(SystemExit) as error:
        run_app(app)
    assert error.value.code == 2
    output = capsys.readouterr().err
    assert "requires an argument" in output
    assert "Choose sr" not in output
    assert not wallet_path.exists()


@pytest.mark.parametrize(
    ("name", "code"),
    [
        ("ed", CRYPTO_ED25519),
        ("ed25519", CRYPTO_ED25519),
        ("sr", CRYPTO_SR25519),
        ("sr25519", CRYPTO_SR25519),
        ("hashed", CRYPTO_HASHED),
        ("hashed-ed25519", CRYPTO_HASHED_ED25519),
        ("ms", 8),
        ("ml-dsa", 8),
        ("falcon512", 9),
        ("falcon-512", 9),
        ("falcon1024", 11),
        ("falcon-1024", 11),
    ],
)
def test_cli_selection_applies_to_both_keys_and_mnemonic_recovery(wallet_path, name, code):
    result = invoke("create", "--crypto-type", name, "--no-password")
    assert result.exit_code == 0, result.output
    details = json.loads(result.output)
    wallet = Wallet("schemes", path=str(wallet_path))
    for role in ("coldkey", "hotkey"):
        key = getattr(wallet, role)
        public = getattr(wallet, role + "pub")
        assert len(details[role + "_mnemonic"].split()) == (24 if code in PQ_CRYPTO_TYPES else 12)
        recovered = Keypair.create_from_mnemonic(details[role + "_mnemonic"], code)
        assert key.crypto_type == public.crypto_type == recovered.crypto_type == code
        assert key.ss58_address == public.ss58_address == recovered.ss58_address
        assert details[role + "_crypto_type"] == wallets.format_crypto_type(code)
        if code in REGISTERED_CRYPTO_TYPES:
            assert bytes(key.hashed_descriptor) == bytes(recovered.hashed_descriptor)
        else:
            payload = b"wallet selection survives signing and recovery"
            assert recovered.verify(payload, key.sign(payload))


@pytest.mark.parametrize(
    ("cold", "hot", "cold_code", "hot_code"),
    [("ed", "sr", CRYPTO_ED25519, CRYPTO_SR25519), ("hashed", "ed", CRYPTO_HASHED, CRYPTO_ED25519)],
)
def test_cli_explicit_hotkey_override(wallet_path, cold, hot, cold_code, hot_code):
    result = invoke("create", "--crypto-type", cold, "--hotkey-crypto-type", hot, "--no-password")
    assert result.exit_code == 0, result.output
    wallet = Wallet("schemes", path=str(wallet_path))
    assert wallet.coldkey.crypto_type == cold_code
    assert wallet.hotkey.crypto_type == hot_code


@pytest.mark.parametrize(
    "code", [CRYPTO_ED25519, CRYPTO_SR25519, CRYPTO_HASHED, CRYPTO_HASHED_ED25519]
)
def test_sdk_create_uses_selected_scheme_for_both_keys(wallet_path, code):
    wallet = wallets.create(
        name="schemes",
        path=str(wallet_path),
        coldkey_crypto_type=code,
        use_password=False,
        on_mnemonic=lambda *_: None,
    )
    assert wallet.coldkey.crypto_type == wallet.hotkey.crypto_type == code


def test_sdk_explicit_ed25519_override_is_not_treated_as_missing(wallet_path):
    wallet = wallets.create(
        name="schemes",
        path=str(wallet_path),
        coldkey_crypto_type=CRYPTO_HASHED,
        hotkey_crypto_type=CRYPTO_ED25519,
        use_password=False,
        on_mnemonic=lambda *_: None,
    )
    assert wallet.coldkey.crypto_type == CRYPTO_HASHED
    assert wallet.hotkey.crypto_type == CRYPTO_ED25519


@pytest.mark.parametrize("name", ["unknown", "5", "13"])
def test_unsupported_scheme_fails_before_creating_keys(wallet_path, name):
    result = invoke("create", "--crypto-type", name, "--no-password")
    assert result.exit_code != 0
    assert "unknown crypto type" in result.output
    assert not wallet_path.exists()


@pytest.mark.parametrize(
    "scheme,code",
    [("ed", 0), ("sr", 1), ("hashed", 4), ("hashed-ed25519", 6), ("mldsa65", 7), ("ms", 8)],
)
@pytest.mark.parametrize("role", ["coldkey", "hotkey"])
def test_cli_recovers_exported_private_key(wallet_path, scheme, code, role):
    from bittensor.sp_core import serialized_keypair_to_keyfile_data

    original = Keypair.create_from_seed(bytes([31]) * 32, code)
    exported = json.loads(serialized_keypair_to_keyfile_data(original))["privateKey"]
    args = [f"regen-{role}", "--crypto-type", scheme, "--private-key", exported]
    if role == "coldkey":
        args.append("--no-password")
    result = invoke(*args)
    assert result.exit_code == 0, result.output
    restored = getattr(Wallet("schemes", path=str(wallet_path)), role)
    assert restored.crypto_type == code
    assert restored.ss58_address == original.ss58_address
    if code in REGISTERED_CRYPTO_TYPES:
        assert restored.hashed_descriptor == original.hashed_descriptor
        generation = 0 if code in FIXED_PQ_CRYPTO_TYPES else 1
        restored, original = restored.at_generation(generation), original.at_generation(generation)
    if code in PQ_CRYPTO_TYPES:
        assert restored.mldsa_current_commitment == original.mldsa_current_commitment
    else:
        assert restored.verify(b"restored key", original.sign(b"restored key"))


@pytest.mark.parametrize("scheme", ["hashed", "hashed-ed25519"])
@pytest.mark.parametrize("role", ["coldkey", "hotkey"])
def test_cli_rejects_long_rotating_private_key_before_writing(wallet_path, scheme, role):
    secret = "ab" * 64
    result = invoke(
        f"regen-{role}", "--crypto-type", scheme, "--type", "hashed", "--private-key", secret
    )
    assert result.exit_code == 2, result.output
    assert "32 bytes" in result.output
    assert secret not in result.output
    assert not wallet_path.exists()


# Regression invariant: cli ed recovery preserves legacy 64 byte backups.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.parametrize("role", ["coldkey", "hotkey"])
def test_cli_ed_recovery_preserves_legacy_64_byte_backups(wallet_path, role):
    original = Keypair.create_from_seed(bytes([32]) * 32, CRYPTO_ED25519)
    backup = (bytes([32]) * 32 + bytes(original.public_key)).hex()
    args = [f"regen-{role}", "--crypto-type", "ed", "--private-key", backup]
    if role == "coldkey":
        args.append("--no-password")
    result = invoke(*args)
    assert result.exit_code == 0, result.output
    assert (
        getattr(Wallet("schemes", path=str(wallet_path)), role).ss58_address
        == original.ss58_address
    )


@pytest.mark.parametrize("option", ["--type", "--hotkey-type"])
def test_missing_account_type_lists_modes(wallet_path, monkeypatch, capsys, option):
    monkeypatch.setattr(sys, "argv", ["btcli", "wallet", "create", option])
    with pytest.raises(SystemExit) as error:
        run_app(app)
    assert error.value.code == 2
    output = capsys.readouterr().err
    assert "standard" in output and "hashed" in output
    assert not wallet_path.exists()


@pytest.mark.parametrize("scheme", ["sr", "ed", "ms", "falcon512", "falcon1024"])
@pytest.mark.parametrize("mode", ["standard", "hashed"])
def test_explicit_scheme_and_mode_create_recover_and_sign(wallet_path, scheme, mode):
    result = invoke("create", "--crypto-type", scheme, "--type", mode, "--no-password")
    assert result.exit_code == 0, result.output
    details = json.loads(result.output)
    wallet = Wallet("schemes", path=str(wallet_path))
    code = wallets.parse_crypto_type(scheme, mode)
    for role in ("coldkey", "hotkey"):
        key = getattr(wallet, role)
        assert key.crypto_type == code
        assert key.account_type == mode
        assert details[role + "_account_type"] == mode
        address = key.ss58_address
        for recovery_args in [
            ["--mnemonic", details[role + "_mnemonic"]],
            ["--private-key", json.loads(serialized_keypair_to_keyfile_data(key))["privateKey"]],
        ]:
            result = invoke(
                "regen-" + role,
                "--crypto-type",
                scheme,
                "--type",
                mode,
                *(["--no-password"] if role == "coldkey" else []),
                "--overwrite",
                *recovery_args,
            )
            assert result.exit_code == 0, result.output
            restored = getattr(Wallet("schemes", path=str(wallet_path)), role)
            assert restored.ss58_address == address
            assert restored.crypto_type == code
        signer = key.at_generation(1) if code in HASHED_CRYPTO_TYPES else key
        if code in PQ_CRYPTO_TYPES:
            signature = signer.sign_mldsa(b"composable accounts")
            args = (
                key.hashed_descriptor,
                signer.hashed_generation,
                signer.hashed_current_commitment,
            )
            assert verify_mldsa_authorization(signature, b"composable accounts", *args)
            assert not verify_mldsa_authorization(signature, b"different message", *args)
        else:
            signature = signer.sign(b"composable accounts")
            assert key.verify(b"composable accounts", signature)
            assert not key.verify(b"different message", signature)
    shown = json.loads(invoke("show", "--offline").output)
    assert shown["coldkey_account_type"] == mode
    listed = json.loads(invoke("list", "--offline").output)
    assert mode in json.dumps(listed)


def test_hotkey_account_mode_can_override_coldkey_mode(wallet_path):
    result = invoke(
        "create",
        "--crypto-type",
        "sr",
        "--type",
        "standard",
        "--hotkey-crypto-type",
        "ed",
        "--hotkey-type",
        "hashed",
        "--no-password",
    )
    assert result.exit_code == 0, result.output
    wallet = Wallet("schemes", path=str(wallet_path))
    assert wallet.coldkey.crypto_type == wallets.parse_crypto_type("sr", "standard")
    assert wallet.hotkey.crypto_type == wallets.parse_crypto_type("ed", "hashed")


@pytest.mark.parametrize("scheme", ["sr", "ed"])
@pytest.mark.parametrize("command", ["new-coldkey", "new-hotkey"])
def test_new_key_commands_default_to_standard(wallet_path, scheme, command):
    result = invoke(
        command, "--crypto-type", scheme, *(["--no-password"] if command == "new-coldkey" else [])
    )
    assert result.exit_code == 0, result.output
    key = getattr(Wallet("schemes", path=str(wallet_path)), command.removeprefix("new-"))
    assert key.crypto_type == wallets.parse_crypto_type(scheme, "standard")


def test_hotkey_scheme_override_defaults_to_standard(wallet_path):
    result = invoke("create", "--hotkey-crypto-type", "ed", "--no-password")
    assert result.exit_code == 0, result.output
    wallet = Wallet("schemes", path=str(wallet_path))
    assert wallet.coldkey.crypto_type == CRYPTO_SR25519
    assert wallet.hotkey.crypto_type == CRYPTO_ED25519


def test_legacy_type_ed_alias_defaults_to_standard(wallet_path):
    result = invoke("create", "--type", "ed", "--no-password")
    assert result.exit_code == 0, result.output
    wallet = Wallet("schemes", path=str(wallet_path))
    assert wallet.coldkey.crypto_type == wallet.hotkey.crypto_type == CRYPTO_ED25519


@pytest.mark.parametrize("mode", ["standard", "hashed"])
@pytest.mark.parametrize("role", ["coldkey", "hotkey"])
def test_sr_seed_recovery_preserves_selected_identity(wallet_path, mode, role):
    seed = "42" * 32
    code = wallets.parse_crypto_type("sr", mode)
    original = Keypair.create_from_seed(bytes.fromhex(seed), code)
    result = invoke(
        f"regen-{role}",
        "--crypto-type",
        "sr",
        "--type",
        mode,
        "--seed",
        seed,
        *(["--no-password"] if role == "coldkey" else []),
    )
    assert result.exit_code == 0, result.output
    restored = getattr(Wallet("schemes", path=str(wallet_path)), role)
    assert restored.crypto_type == code
    assert restored.ss58_address == original.ss58_address


@pytest.mark.parametrize("scheme", ["ms", "ml-dsa"])
@pytest.mark.parametrize("role", ["coldkey", "hotkey"])
@pytest.mark.parametrize("source", ["mnemonic", "seed", "private-key"])
def test_fixed_mldsa_recovery_preserves_identity(wallet_path, scheme, role, source):
    secret = Keypair.generate_mnemonic(24) if source == "mnemonic" else "31" * 32
    original = (
        Keypair.create_from_mnemonic(secret, 8)
        if source == "mnemonic"
        else Keypair.create_from_seed(bytes.fromhex(secret), 8)
    )
    result = invoke(
        f"regen-{role}",
        "--crypto-type",
        scheme,
        f"--{source}",
        secret,
        *(["--no-password"] if role == "coldkey" else []),
    )
    assert result.exit_code == 0, result.output
    restored = getattr(Wallet("schemes", path=str(wallet_path)), role)
    assert restored.crypto_type == 8
    assert restored.account_type == "standard"
    assert restored.ss58_address == original.ss58_address
    assert restored.hashed_descriptor == original.hashed_descriptor


@pytest.mark.parametrize("scheme", ["sr", "ed"])
@pytest.mark.parametrize("mode", ["standard", "hashed"])
def test_receiving_address_verification_preserves_scheme_and_mode(wallet_path, scheme, mode):
    from bittensor.receiving import receiving_address

    key = Keypair.create_from_seed(bytes([53]) * 32, wallets.parse_crypto_type(scheme, mode))
    if key.crypto_type in wallets.CLASSICAL_HASHED_CRYPTO_TYPES:
        key = key.at_generation(1)
    signature = bytes(key.sign(b"mode binding")).hex()
    address = receiving_address(key)
    for selected_scheme, selected_mode, success in (
        (scheme, None, True),
        (scheme, mode, True),
        (scheme, "hashed" if mode == "standard" else "standard", False),
        ("ed" if scheme == "sr" else "sr", None, False),
    ):
        result = invoke(
            "verify",
            "--message",
            "mode binding",
            "--signature",
            signature,
            "--ss58",
            address,
            "--crypto-type",
            selected_scheme,
            *(["--type", selected_mode] if selected_mode else []),
        )
        assert (result.exit_code == 0) == success, result.output


@pytest.mark.parametrize("alias", ["mldsa65", "mldsa", "ml-dsa-65", "7"])
def test_mldsa_wallet_defaults_to_256_bit_entropy_and_restores(wallet_path, alias):
    seen = []
    wallet = wallets.create(
        name="schemes",
        path=str(wallet_path),
        coldkey_crypto_type=wallets.parse_crypto_type(alias),
        use_password=False,
        on_mnemonic=lambda role, phrase: seen.append((role, phrase)),
    )
    assert len(seen) == 2
    for role, phrase in seen:
        assert len(phrase.split()) == 24
        restored = Keypair.create_from_mnemonic(phrase, 7)
        assert restored.crypto_type == 7
        assert restored.ss58_address == getattr(wallet, role).ss58_address
        assert restored.hashed_descriptor == getattr(wallet, role).hashed_descriptor


def test_mldsa_short_mnemonic_rejected_before_wallet_write(wallet_path):
    with pytest.raises(ValueError, match="24-word"):
        wallets.create(name="schemes", path=str(wallet_path), coldkey_crypto_type=7, n_words=12)
    assert not wallet_path.exists()


# Regression invariant: mixed wallet json creation preserves existing keys on invalid words.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.parametrize("coldkey_type", [CRYPTO_ED25519, CRYPTO_SR25519])
@pytest.mark.parametrize("hotkey_type", PQ_CRYPTO_TYPES)
def test_mixed_wallet_json_creation_preserves_existing_keys_on_invalid_words(
    wallet_path, coldkey_type, hotkey_type
):
    wallets.create(
        name="schemes", path=str(wallet_path), use_password=False, on_mnemonic=lambda *_: None
    )
    before = {
        p.relative_to(wallet_path): p.read_bytes() for p in wallet_path.rglob("*") if p.is_file()
    }
    result = invoke(
        "create",
        "--crypto-type",
        str(coldkey_type),
        "--hotkey-crypto-type",
        str(hotkey_type),
        "--n-words",
        "12",
        "--overwrite",
        "--no-password",
    )
    assert result.exit_code != 0
    assert "24-word" in result.output
    assert "coldkey_mnemonic" not in json.loads(result.output)
    after = {
        p.relative_to(wallet_path): p.read_bytes() for p in wallet_path.rglob("*") if p.is_file()
    }
    assert after == before


# Regression invariant: wallet create validates both schemes before generating keys.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.parametrize(
    "hotkey_options",
    [
        {"hotkey_crypto_type": 255},
        {"hotkey_account_type": "invalid"},
        {"hotkey_crypto_type": 7, "n_words": 12},
    ],
)
def test_wallet_create_validates_both_schemes_before_generating_keys(wallet_path, hotkey_options):
    seen = []
    with pytest.raises(ValueError):
        wallets.create(
            name="schemes",
            path=str(wallet_path),
            use_password=False,
            on_mnemonic=lambda *args: seen.append(args),
            **hotkey_options,
        )
    assert seen == []
    assert not wallet_path.exists()


@pytest.mark.parametrize("n_words", [None, 24])
def test_mixed_wallet_creation_keeps_each_keys_valid_word_count(wallet_path, n_words):
    seen = {}
    wallet = wallets.create(
        name="schemes",
        path=str(wallet_path),
        use_password=False,
        coldkey_crypto_type=CRYPTO_SR25519,
        hotkey_crypto_type=7,
        n_words=n_words,
        on_mnemonic=lambda role, phrase: seen.update({role: phrase}),
    )
    assert len(seen["coldkey"].split()) == (12 if n_words is None else 24)
    assert len(seen["hotkey"].split()) == 24
    for role, phrase in seen.items():
        key = getattr(wallet, role)
        assert (
            Keypair.create_from_mnemonic(phrase, key.crypto_type).ss58_address == key.ss58_address
        )


def test_ecdsa_wallet_cli_create_recover_sign_verify_and_extrinsic(wallet_path):
    from bittensor import sp_core
    from bittensor._transport import extrinsics as ex
    from tests.conftest import golden, golden_codec

    result = invoke("create", "--crypto-type", "ecdsa", "--no-password")
    assert result.exit_code == 0, result.output
    details = json.loads(result.output)
    assert details["coldkey_signing_scheme"] == "ecdsa"
    assert details["hotkey_signing_scheme"] == "ecdsa"
    wallet = Wallet("schemes", path=str(wallet_path))
    assert wallet.coldkey.crypto_type == sp_core.CRYPTO_ECDSA
    assert wallet.hotkey.crypto_type == sp_core.CRYPTO_ECDSA

    for role in ("coldkey", "hotkey"):
        key = getattr(wallet, role)
        private_hex = json.loads(serialized_keypair_to_keyfile_data(key))["privateKey"]
        args = [f"regen-{role}", "--crypto-type", "ec", "--private-key", private_hex, "--overwrite"]
        if role == "coldkey":
            args.append("--no-password")
        regen = invoke(*args)
        assert regen.exit_code == 0, regen.output
        reloaded = getattr(Wallet("schemes", path=str(wallet_path)), role)
        assert reloaded.ss58_address == key.ss58_address
        assert reloaded.crypto_type == sp_core.CRYPTO_ECDSA

    msg = "ecdsa wallet cli sign test"
    sig_hex = bytes(wallet.coldkey.sign(msg.encode())).hex()
    assert len(sig_hex) == 130
    verified = invoke(
        "verify",
        "--crypto-type",
        "ecdsa",
        "--ss58",
        wallet.coldkey.ss58_address,
        "--message",
        msg,
        "--signature",
        sig_hex,
    )
    assert verified.exit_code == 0, verified.output
    assert json.loads(verified.output)["valid"] is True

    codec = golden_codec()
    network = golden()["network"]
    recipient = golden()["ss58"][1]["address"]
    call = codec.compose_call("Balances", "transfer_keep_alive", {"dest": recipient, "value": 1})
    unsigned = ex.prepare_extrinsic(
        codec,
        call,
        address=wallet.coldkey.ss58_address,
        public_key=bytes(wallet.coldkey.public_key),
        crypto_type=sp_core.CRYPTO_ECDSA,
        era="00",
        nonce=0,
        tip=0,
        genesis_hash=network["genesis_hash"],
        era_block_hash=network["genesis_hash"],
    )
    signed = ex.attach_signature(codec, unsigned, bytes(wallet.coldkey.sign(unsigned.payload)))
    decoded = codec.decode_extrinsic(signed.data)
    assert decoded["address"] == wallet.coldkey.ss58_address
    assert "Ecdsa" in decoded["signature"]
