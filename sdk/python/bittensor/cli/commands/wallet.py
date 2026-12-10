"""`btcli wallet`: create, regenerate, and list keys."""

from __future__ import annotations

import asyncio
import ipaddress
import json
import os
import re
import shlex
import sys
import urllib.parse
import urllib.request
from dataclasses import dataclass
from datetime import datetime, timedelta
from pathlib import Path
from typing import Any, Optional, TypedDict

import typer
from rich.text import Text

from ... import calls, macos_password, storage, wallets
from ... import config as cfg
from ...balance import Balance
from ...intents import (
    AssociateHotkey,
    SetIdentity,
    SwapColdkey,
    SwapHotkey,
    Transfer,
)
from ...keyfiles import KeyfileError, WrongPasswordError
from ...masked_input import masked_input
from ...receiving import parse_recipient
from ...settings import BLOCKTIME, DOCS_URL, query_docs_url, resolve_endpoint
from ...signing import WalletSigner
from ...sp_core import keyfile_data_is_encrypted, ss58_decode
from ...timelock import format_duration
from ...wallet_registration import registration_deposit_for_types
from .. import multisig_helpers as ms_helpers
from .. import wallet_addresses
from ..context import AppContext, address_cli_name, ctx_of, ss58_param_help
from ..globals import with_globals, with_tx_globals, with_unlock_globals
from ..helpers import (
    STAKE_LIST_TITLE,
    annotate_stake_groups_with_locks,
    chain_identity_names,
    combine_root_yields,
    dust_note,
    filter_stakes,
    format_balance,
    format_root_yield_value,
    has_root_yield_context,
    human_balance_fields,
    list_coldkeys,
    list_wallets_with_hotkeys,
    local_address_names,
    netuid_groups,
    root_yield_record,
    split_dust,
    wallet_balance_row,
    wallet_balance_rows,
    wallet_inspect_data,
    wallet_neuron_rows,
    wallet_overview_rows,
    wallet_registration_rows,
)
from ..output import _bidi_isolate
from ..prompt import PromptSpec, confirm_wallet, fill_missing, interactive
from ..secrets import copy_secret_to_clipboard, warn_argv_secrets
from ..stake_picker import dest_account_spec
from ..tx import resolve_all_amount

app = typer.Typer(
    no_args_is_help=True,
    help=f"Create and manage wallets.\n\nDocs: {DOCS_URL}/concepts/wallets",
)

# Semantic --help sections (btcli-style) instead of one long command list.
PANEL_MANAGE = "Wallet management"
PANEL_SECURITY = "Security & recovery"
PANEL_OPS = "Wallet operations"
PANEL_INFO = "Wallet information"
PANEL_IDENTITY = "Identity"

# Registered at the bottom of the module so the Security & recovery panel
# doesn't render first (panels appear in command-registration order).
keychain_app = typer.Typer(
    no_args_is_help=True, help="Store coldkey passwords in the macOS Keychain."
)

_CRYPTO_TYPE_HELP = (
    "Signing scheme: sr/sr25519 (default), ed/ed25519, ms (ML-DSA-65), falcon512, or falcon1024. "
    "Select --type hashed to add rotation to any scheme. Legacy crypto-type names remain supported."
)
_ACCOUNT_TYPE_HELP = (
    "Account mode: standard (fixed signing key) or hashed (rotating keys). "
    "New wallets default to standard; restore using the original mode."
)

_SEED_HELP = (
    "32-byte hex seed (alternative to --mnemonic). Avoid passing on the command "
    "line (it leaks to shell history and the process list)."
)

_PRIVATE_KEY_HELP = (
    "Hex privateKey from a decrypted keyfile: 32 bytes for ed/hashed, "
    "64 bytes for sr (legacy 64-byte ed keys also accepted), optional 0x prefix. "
    "Select the original --crypto-type. This is not generally the same as --seed: "
    "the first 32 bytes of an sr25519 private key are not a usable seed. Avoid "
    "passing on the command line (it leaks to shell history and the process list)."
)

_N_WORDS_HELP = (
    "Number of words in the generated mnemonic: 12, 15, 18, 21, or 24. "
    "Post-quantum schemes require 24 words; sr/ed retain their existing defaults."
)

_NO_PASSWORD_HELP = (
    "Store the coldkey unencrypted on disk. Anyone who can read the file can "
    "spend from it; only use this for test or throwaway keys."
)

_OVERWRITE_HELP = (
    "Replace existing key files with the same name. The old key becomes "
    "unrecoverable unless you have its mnemonic or a backup."
)

_JSON_PATH_HELP = (
    "Path to a PolkadotJS encrypted JSON keystore to import (alternative to "
    "--mnemonic or --seed). Tilde paths are expanded."
)

_JSON_PASSWORD_HELP = (
    "Passphrase for the encrypted JSON keystore. Prompted securely if "
    "--json-path is set and this is omitted."
)

_SEED_RE = re.compile(r"(0x)?[0-9a-fA-F]{64}")
_PRIVATE_KEY_RE = re.compile(r"(0x)?[0-9a-fA-F]{128}")


def _address_fields(app_ctx: AppContext, public, *, role: str = "") -> dict[str, Any]:
    return wallet_addresses.address_fields(public, network=app_ctx.network, role=role)


def _hashed_recovery_hint(app_ctx: AppContext, *crypto_types: int) -> None:
    if (
        any(kind in wallets.REGISTERED_CRYPTO_TYPES for kind in crypto_types)
        and not app_ctx.output.json_mode
    ):
        app_ctx.output.message(
            "Recovery: save the signing scheme and account type with each phrase; "
            "restore with matching `--crypto-type` and `--type`."
        )


def _public_recovery_type(
    app_ctx: AppContext, address: str, public_key: str | None, crypto_type: int
) -> int:
    recipient = parse_recipient(address)
    if recipient.descriptor is not None:
        return wallets.Keypair.from_hashed_descriptor(recipient.descriptor).crypto_type
    if crypto_type in wallets.FIXED_PQ_CRYPTO_TYPES:
        return crypto_type
    if crypto_type in wallets.REGISTERED_CRYPTO_TYPES:
        raise ValueError(
            "hashed watch-only recovery requires the complete receiving address; "
            "copy it from `btcli wallet show`"
        )
    if public_key is None:
        raise ValueError("--public-key is required when recovering from a legacy ss58 address")
    return crypto_type


def _resolve_key_secret(
    app_ctx: AppContext,
    kind: str,
    mnemonic: Optional[str],
    seed: Optional[str],
    private_key: Optional[str] = None,
    crypto_type: int = wallets.DEFAULT_CRYPTO_TYPE,
) -> tuple[Optional[str], Optional[str], Optional[str]]:
    """Settle mnemonic / seed / private_key for a regen command.

    Exactly one source. When none are passed, prompt securely and auto-detect:
    128 hex chars → private key, 64 hex chars → seed, anything else → mnemonic.
    """
    provided = sum(bool(value) for value in (mnemonic, seed, private_key))
    if provided > 1:
        app_ctx.output.error("pass only one of `--mnemonic`, `--seed`, or `--private-key`")
        raise typer.Exit(2)
    if private_key is not None:
        lengths = (
            (32,)
            if crypto_type in wallets.REGISTERED_CRYPTO_TYPES
            else (32, 64)
            if crypto_type == wallets.CRYPTO_ED25519
            else (64,)
        )
        valid = (32 in lengths and _SEED_RE.fullmatch(private_key)) or (
            64 in lengths and _PRIVATE_KEY_RE.fullmatch(private_key)
        )
        if not valid:
            expected = " or ".join(str(length) for length in lengths)
            app_ctx.output.error(
                f"private key must be {expected} bytes of hex for "
                f"{wallets.format_crypto_type(crypto_type)} (optional 0x prefix)"
            )
            raise typer.Exit(2)
        return None, None, private_key
    if seed is not None:
        # Validate here: the wallet lib panics (rust) on malformed hex.
        if not _SEED_RE.fullmatch(seed):
            app_ctx.output.error(
                "seed must be 32 bytes of hex (64 hex characters, optional 0x prefix); "
                "for a 64-byte keyfile privateKey use --private-key"
            )
            raise typer.Exit(2)
        return None, seed, None
    if mnemonic is not None:
        return mnemonic, None, None
    if not interactive(app_ctx):
        app_ctx.output.error(
            "missing required option: `--mnemonic`, `--seed`, or `--private-key`",
            help="pass one explicitly, or run on a terminal to be prompted",
        )
        raise typer.Exit(2)
    answer = typer.prompt(f"{kind} mnemonic, hex seed, or private key", hide_input=True).strip()
    if _PRIVATE_KEY_RE.fullmatch(answer):
        return _resolve_key_secret(app_ctx, kind, None, None, answer, crypto_type)
    if _SEED_RE.fullmatch(answer):
        return None, answer, None
    return answer, None, None


def _resolve_coldkey_source(
    app_ctx: AppContext,
    mnemonic: Optional[str],
    seed: Optional[str],
    private_key: Optional[str],
    json_path: Optional[str],
    json_password: Optional[str],
    crypto_type: int = wallets.DEFAULT_CRYPTO_TYPE,
) -> tuple[Optional[str], Optional[str], Optional[str], Optional[tuple[str, str]]]:
    """Resolve exactly one coldkey source: mnemonic, seed, private key, or JSON."""
    provided = sum(bool(value) for value in (mnemonic, seed, private_key, json_path))
    if provided > 1:
        app_ctx.output.error(
            "pass only one of `--mnemonic`, `--seed`, `--private-key`, or `--json-path`"
        )
        raise typer.Exit(2)

    if json_path:
        expanded = str(Path(json_path).expanduser())
        keystore_path = Path(expanded)
        if not keystore_path.is_file():
            app_ctx.output.error(f"JSON file does not exist: {expanded}")
            raise typer.Exit(2)
        json_data = keystore_path.read_text()
        if not json_password:
            if not interactive(app_ctx):
                app_ctx.output.error(
                    "missing required option: `--json-password`",
                    help="pass it explicitly, or run on a terminal to be prompted",
                )
                raise typer.Exit(2)
            json_password = masked_input("Enter the backup password for the JSON file: ")
        if not json_password:
            app_ctx.output.error("JSON keystore password cannot be empty")
            raise typer.Exit(2)
        return None, None, None, (json_data, json_password)

    mnemonic, seed, private_key = _resolve_key_secret(
        app_ctx, "Coldkey", mnemonic, seed, private_key, crypto_type
    )
    return mnemonic, seed, private_key, None


def _resolve_crypto_type(
    app_ctx: AppContext,
    value: str,
    account_type: str | None = None,
    *,
    creating: bool = False,
    recovering: bool = False,
) -> int:
    try:
        if account_type is not None and account_type not in ("standard", "hashed"):
            # Preserve the former --type alias for scheme-only commands.
            if value != "sr25519":
                raise ValueError(
                    "--type selects standard or hashed; put the signing scheme in --crypto-type"
                )
            value, account_type = account_type, None
        return wallets.parse_crypto_type(value, account_type)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)


class _UnlockOptions(TypedDict):
    password_file: Optional[str]
    macos_prompt: bool
    keychain: bool


def _unlock_options(app_ctx: AppContext) -> _UnlockOptions:
    return {
        "password_file": app_ctx.wallet_password_file,
        "macos_prompt": app_ctx.macos_password,
        "keychain": app_ctx.keychain_password,
    }


def _is_wrong_password(error: BaseException) -> bool:
    if isinstance(error, WrongPasswordError):
        return True
    cause = error.__cause__
    if isinstance(cause, WrongPasswordError):
        return True
    return str(error).lower().startswith("wrong password")


def _report_unlock_error(app_ctx: AppContext, error: BaseException) -> None:
    """Print a rustc-style unlock failure and exit (no traceback)."""
    if _is_wrong_password(error):
        help_text = (
            "re-save with `btcli wallet keychain save`"
            if app_ctx.keychain_password
            else "re-run and enter the coldkey password used when the key was created"
        )
        app_ctx.output.error("wrong password", help=help_text)
    else:
        text = str(error).strip()
        if text.endswith("."):
            text = text[:-1]
        if text:
            text = text[0].lower() + text[1:]
        app_ctx.output.error(text or "could not unlock coldkey")
    raise typer.Exit(1)


@dataclass(frozen=True)
class _PreparedRegistration:
    payer: Any
    payer_name: str
    roles: tuple[str, ...]
    deposit: Balance


def _prepare_hashed_creation(
    app_ctx: AppContext,
    crypto_types: dict[str, int],
    registration_payer: str | None,
    *,
    use_existing_coldkey: bool = False,
    creating: bool = True,
) -> _PreparedRegistration | None:
    """Approve the live reserve before generating or replacing any key material."""
    roles = tuple(
        role for role, kind in crypto_types.items() if kind in wallets.HASHED_CRYPTO_TYPES
    )
    if not roles:
        return None
    if app_ctx.dry_run:
        app_ctx.output.error(
            "--dry-run is not supported for hashed account creation or registration",
            help="no keys were created and no transaction was submitted",
        )
        raise typer.Exit(1)
    if not interactive(app_ctx):
        app_ctx.output.error(
            "hashed account creation or registration requires an explicit "
            "y/n registration confirmation",
            help="run interactively without --json or --quiet; --yes does not approve the deposit",
        )
        raise typer.Exit(1)
    if not registration_payer and use_existing_coldkey:
        registration_payer = app_ctx.wallet_name
    if not registration_payer:
        values: dict[str, Any] = {}
        fill_missing(
            app_ctx,
            [
                PromptSpec(
                    field="registration_payer",
                    flag="--registration-payer",
                    help="Existing funded wallet whose coldkey pays the deposit and fees.",
                    parse=lambda _ctx, value: value.strip(),
                )
            ],
            values,
        )
        registration_payer = values["registration_payer"]
    payer_wallet = wallets.open_wallet(name=registration_payer, path=app_ctx.wallet_path)
    target_wallet = app_ctx.wallet()
    if not use_existing_coldkey and (
        Path(payer_wallet.coldkey_file.path).resolve()
        == Path(target_wallet.coldkey_file.path).resolve()
    ):
        app_ctx.output.error(
            "the registration payer must be a different existing wallet",
            help="the new coldkey has no funds and cannot pay its own registration deposit",
        )
        raise typer.Exit(1)
    try:
        payer_signer = WalletSigner(payer_wallet, "coldkey", **_unlock_options(app_ctx))
        payer_account = payer_signer.ss58_address
        if not payer_wallet.coldkey_file.exists_on_device():
            raise ValueError("registration payer has no local signing key")
    except (KeyfileError, ValueError, OSError) as error:
        _report_unlock_error(app_ctx, error)

    async def quote(client):
        return await registration_deposit_for_types(
            client, tuple(crypto_types[role] for role in roles)
        )

    deposit = app_ctx.run(quote)
    app_ctx.output.message(
        "WARNING: Hashed accounts must be registered and finalized before receiving funds "
        "or publicly sharing either address. Third parties can otherwise block registration, "
        "potentially making funds inaccessible. Registration is sent through MEV Shield."
    )
    reserve_action = "permanently lock" if creating else "authorize up to"
    app_ctx.output.message(
        f"Register {', '.join(roles)} on {app_ctx.network}: {reserve_action} "
        f"{deposit.decimal:f} TAO total from wallet {registration_payer!r} "
        f"({payer_account}), plus transaction fees. The deposit cannot be withdrawn."
    )
    if not creating:
        app_ctx.output.message(
            "Only missing registrations lock a new deposit; "
            "already registered keys are not charged."
        )
    try:
        accepted = app_ctx.output.confirm(
            "Create and register these hashed accounts and pay the deposit?"
            if creating
            else "Register these hashed accounts and pay the deposit?"
        )
    except (EOFError, KeyboardInterrupt):
        app_ctx.output.message(
            "Cancelled; no wallet keys were created or replaced and no transaction submitted."
        )
        raise typer.Exit(130) from None
    if not accepted:
        app_ctx.output.message(
            "Cancelled; no wallet keys were created or replaced and no transaction submitted."
        )
        raise typer.Exit(1)
    # Unlock only after explicit deposit consent, and before writing new keys.
    try:
        payer = payer_signer._unlock()
    except (KeyfileError, ValueError, OSError) as error:
        _report_unlock_error(app_ctx, error)
    return _PreparedRegistration(payer, registration_payer, roles, deposit)


def _finish_hashed_creation(app_ctx: AppContext, wallet, prepared: _PreparedRegistration | None):
    if prepared is None:
        return None

    async def register(client):
        return await client.register_wallet(
            wallet,
            payer=prepared.payer,
            roles=prepared.roles,
            max_registration_deposit=prepared.deposit,
        )

    try:
        with app_ctx.output.activity(
            "registering through MEV Shield and waiting for finalization…"
        ):
            return app_ctx.run(register)
    except BaseException:
        # Submission can succeed even if the connection is lost. Never delete
        # persisted recovery material or generate replacement keys on retry.
        retry = shlex.join(
            [
                "btcli",
                "wallet",
                "register",
                "--wallet",
                app_ctx.wallet_name,
                "--wallet-hotkey",
                app_ctx.hotkey_name,
                "--wallet-path",
                app_ctx.wallet_path,
                "--network",
                app_ctx.network,
                "--registration-payer",
                prepared.payer_name,
                "--key",
                "both" if len(prepared.roles) == 2 else prepared.roles[0],
            ]
        )
        app_ctx.output.message(
            "Registration was not confirmed finalized. Your key files are saved; "
            "keep the recovery phrases. Do not use or publicly share either address. "
            "Retry with the same keys:\n" + retry
        )
        raise


def _creation_address_fields(app_ctx: AppContext, public, registration, *, role: str = ""):
    fields = _address_fields(app_ctx, public, role=role)
    if registration is not None and public.ss58_address in registration.accounts:
        prefix = f"{role}_" if role else ""
        fields[prefix + "registration"] = "registered"
        fields[prefix + "registration_block_hash"] = registration.finalized_block_hash
    return fields


@app.command(rich_help_panel=PANEL_MANAGE)
@with_unlock_globals
def create(
    ctx: typer.Context,
    n_words: Optional[int] = typer.Option(None, "--n-words", help=_N_WORDS_HELP + " Default: 12."),
    no_password: bool = typer.Option(False, "--no-password", help=_NO_PASSWORD_HELP),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
    hotkey_account_type: Optional[str] = typer.Option(
        None, "--hotkey-type", help="Hotkey account mode; defaults to --type."
    ),
    hotkey_crypto_type: Optional[str] = typer.Option(
        None,
        "--hotkey-crypto-type",
        help="Hotkey type; defaults to --crypto-type. Override to use a different scheme.",
    ),
    registration_payer: Optional[str] = typer.Option(
        None,
        "--registration-payer",
        help="Existing funded wallet paying hashed registration deposits and fees.",
    ),
):
    """Create a new coldkey and hotkey.

    Writes key files under the wallet path and prints each key's mnemonic to
    the terminal — record them somewhere safe, they are the only way to
    recover the keys. Prompts for a coldkey encryption password unless
    --no-password is given; the hotkey is always stored unencrypted.

    Hashed keys require y/n approval of registration and the live deposit before
    key creation. No cancels creation. Yes registers through MEV Shield and waits
    for finalization; --yes does not bypass this deposit confirmation.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet name to create.",
        must_exist=False,
        hotkey_help="Name for the new hotkey.",
        hotkey_must_exist=False,
    )
    coldkey_crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type, creating=True)
    inherited_mode = account_type if account_type in ("standard", "hashed") else None
    hotkey_crypto = (
        coldkey_crypto
        if hotkey_crypto_type is None and hotkey_account_type is None
        else _resolve_crypto_type(
            app_ctx,
            wallets.signing_scheme_name(coldkey_crypto)
            if hotkey_crypto_type is None
            else hotkey_crypto_type,
            inherited_mode if hotkey_account_type is None else hotkey_account_type,
            creating=True,
        )
    )
    prepared = _prepare_hashed_creation(
        app_ctx, {"coldkey": coldkey_crypto, "hotkey": hotkey_crypto}, registration_payer
    )
    mnemonics: dict[str, str] = {}

    def _on_mnemonic(role: str, mnemonic: str) -> None:
        mnemonics[f"{role}_mnemonic"] = mnemonic
        app_ctx.output.mnemonic(role, mnemonic)

    try:
        wallet = wallets.create(
            name=app_ctx.wallet_name,
            hotkey=app_ctx.hotkey_name,
            path=app_ctx.wallet_path,
            n_words=n_words,
            use_password=not no_password,
            overwrite=overwrite,
            coldkey_crypto_type=coldkey_crypto,
            hotkey_crypto_type=hotkey_crypto,
            on_mnemonic=_on_mnemonic,
        )
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    registration = _finish_hashed_creation(app_ctx, wallet, prepared)
    fields = {
        "coldkey": app_ctx.wallet_name,
        "hotkey": app_ctx.hotkey_name,
        "coldkey_crypto_type": wallets.format_crypto_type(coldkey_crypto),
        "coldkey_account_type": wallets.account_type_name(coldkey_crypto),
        "coldkey_signing_scheme": wallets.signing_scheme_name(coldkey_crypto),
        "hotkey_crypto_type": wallets.format_crypto_type(hotkey_crypto),
        "hotkey_account_type": wallets.account_type_name(hotkey_crypto),
        "hotkey_signing_scheme": wallets.signing_scheme_name(hotkey_crypto),
        **_creation_address_fields(app_ctx, wallet.coldkeypub, registration, role="coldkey"),
        "path": app_ctx.wallet_path,
    }
    if hotkey_crypto in wallets.REGISTERED_CRYPTO_TYPES:
        fields.update(
            _creation_address_fields(app_ctx, wallet.hotkeypub, registration, role="hotkey")
        )
    # Human mode already showed the mnemonics above; JSON carries them in the
    # payload so scripted consumers can capture them.
    app_ctx.output.wallet_detail("created wallet", fields, json_fields={**fields, **mnemonics})
    _hashed_recovery_hint(app_ctx, coldkey_crypto, hotkey_crypto)
    app_ctx.output.mnemonic_clear_hint()


@app.command("new-coldkey", rich_help_panel=PANEL_MANAGE)
@with_unlock_globals
def new_coldkey(
    ctx: typer.Context,
    n_words: Optional[int] = typer.Option(None, "--n-words", help=_N_WORDS_HELP + " Default: 12."),
    no_password: bool = typer.Option(False, "--no-password", help=_NO_PASSWORD_HELP),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
    registration_payer: Optional[str] = typer.Option(
        None,
        "--registration-payer",
        help="Existing funded wallet paying hashed registration deposits and fees.",
    ),
):
    """Create a new coldkey in the configured wallet.

    Writes coldkey files under the wallet path and prints the mnemonic to the
    terminal — record it somewhere safe, it is the only way to recover the
    key. Prompts for an encryption password unless --no-password is given.
    Hashed keys require y/n approval before creation, then register through MEV
    Shield and wait for finalization. No cancels without changing key files.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(app_ctx, help_text="Wallet to create the coldkey in.", must_exist=False)
    crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type, creating=True)
    prepared = _prepare_hashed_creation(app_ctx, {"coldkey": crypto}, registration_payer)
    mnemonics: dict[str, str] = {}

    def _on_mnemonic(mnemonic: str) -> None:
        mnemonics["mnemonic"] = mnemonic
        app_ctx.output.mnemonic("coldkey", mnemonic)

    try:
        wallet = wallets.new_coldkey(
            name=app_ctx.wallet_name,
            path=app_ctx.wallet_path,
            n_words=n_words,
            use_password=not no_password,
            overwrite=overwrite,
            crypto_type=crypto,
            on_mnemonic=_on_mnemonic,
        )
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    registration = _finish_hashed_creation(app_ctx, wallet, prepared)
    fields = {
        "wallet": app_ctx.wallet_name,
        "crypto_type": wallets.format_crypto_type(crypto),
        "account_type": wallets.account_type_name(crypto),
        "signing_scheme": wallets.signing_scheme_name(crypto),
        **_creation_address_fields(app_ctx, wallet.coldkeypub, registration),
    }
    app_ctx.output.wallet_detail("created coldkey", fields, json_fields={**fields, **mnemonics})
    _hashed_recovery_hint(app_ctx, crypto)
    app_ctx.output.mnemonic_clear_hint()


@app.command("new-hotkey", rich_help_panel=PANEL_MANAGE)
@with_unlock_globals
def new_hotkey(
    ctx: typer.Context,
    n_words: Optional[int] = typer.Option(None, "--n-words", help=_N_WORDS_HELP + " Default: 12."),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
    registration_payer: Optional[str] = typer.Option(
        None,
        "--registration-payer",
        help="Wallet paying hashed registration; defaults to this wallet's coldkey.",
    ),
):
    """Create a new hotkey in the configured wallet.

    Writes the hotkey file (stored unencrypted) under the wallet path and
    prints its mnemonic to the terminal — record it if you need to
    regenerate the hotkey later. Hashed keys require y/n approval before creation,
    then register through MEV Shield and wait for finalization. No cancels without
    changing key files.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet to create the hotkey in.",
        must_exist=False,
        hotkey_help="Name for the new hotkey.",
        hotkey_must_exist=False,
    )
    crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type, creating=True)
    prepared = _prepare_hashed_creation(
        app_ctx, {"hotkey": crypto}, registration_payer, use_existing_coldkey=True
    )
    mnemonics: dict[str, str] = {}

    def _on_mnemonic(mnemonic: str) -> None:
        mnemonics["mnemonic"] = mnemonic
        app_ctx.output.mnemonic("hotkey", mnemonic)

    wallet = wallets.new_hotkey(
        name=app_ctx.wallet_name,
        hotkey=app_ctx.hotkey_name,
        path=app_ctx.wallet_path,
        n_words=n_words,
        overwrite=overwrite,
        crypto_type=crypto,
        on_mnemonic=_on_mnemonic,
    )
    registration = _finish_hashed_creation(app_ctx, wallet, prepared)
    fields = {
        "wallet": app_ctx.wallet_name,
        "hotkey": app_ctx.hotkey_name,
        "crypto_type": wallets.format_crypto_type(crypto),
        "account_type": wallets.account_type_name(crypto),
        "signing_scheme": wallets.signing_scheme_name(crypto),
        **_creation_address_fields(app_ctx, wallet.hotkeypub, registration),
    }
    app_ctx.output.wallet_detail("created hotkey", fields, json_fields={**fields, **mnemonics})
    _hashed_recovery_hint(app_ctx, crypto)
    app_ctx.output.mnemonic_clear_hint()


@app.command("register", rich_help_panel=PANEL_MANAGE)
@with_unlock_globals
def register_wallet(
    ctx: typer.Context,
    registration_payer: Optional[str] = typer.Option(
        None,
        "--registration-payer",
        help="Existing funded wallet paying the registration deposits and fees.",
    ),
    key: str = typer.Option("both", "--key", help="Keys to register: coldkey, hotkey, or both."),
):
    """Register saved hashed keys through MEV Shield without generating new keys.

    Use this to retry after creation's registration could not be confirmed.
    Already registered keys are verified and are not charged again.
    """
    app_ctx: AppContext = ctx_of(ctx)
    if key not in ("coldkey", "hotkey", "both"):
        raise typer.BadParameter("choose coldkey, hotkey, or both", param_hint="--key")
    wallet = app_ctx.wallet()
    roles = ("coldkey", "hotkey") if key == "both" else (key,)
    try:
        crypto_types = {role: getattr(wallet, role + "pub").crypto_type for role in roles}
    except (KeyfileError, ValueError, OSError) as error:
        _report_unlock_error(app_ctx, error)
    prepared = _prepare_hashed_creation(
        app_ctx, crypto_types, registration_payer, use_existing_coldkey=True, creating=False
    )
    result = _finish_hashed_creation(app_ctx, wallet, prepared)
    if result is None:
        app_ctx.output.message("These standard keys do not require hashed-account registration.")
        return
    fields: dict[str, Any] = {"wallet": app_ctx.wallet_name}
    for role in result.roles:
        fields.update(
            _creation_address_fields(app_ctx, getattr(wallet, role + "pub"), result, role=role)
        )
    app_ctx.output.wallet_detail("registered wallet", fields)


@app.command("regen-coldkey", rich_help_panel=PANEL_SECURITY)
@with_globals
def regen_coldkey(
    ctx: typer.Context,
    mnemonic: str = typer.Option(
        None,
        "--mnemonic",
        help="Coldkey mnemonic. Prompted for securely if omitted; avoid passing on "
        "the command line (it leaks to shell history and the process list).",
    ),
    seed: str = typer.Option(None, "--seed", help=_SEED_HELP),
    private_key: str = typer.Option(None, "--private-key", help=_PRIVATE_KEY_HELP),
    json_path: str | None = typer.Option(
        None,
        "--json-path",
        "-j",
        help=_JSON_PATH_HELP,
    ),
    json_password: str | None = typer.Option(
        None,
        "--json-password",
        help=_JSON_PASSWORD_HELP,
    ),
    no_password: bool = typer.Option(False, "--no-password", help=_NO_PASSWORD_HELP),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
):
    """Regenerate a coldkey from a mnemonic, seed, private key, or JSON keystore.

    Pass exactly one of --mnemonic, --seed, --private-key, or --json-path; if
    none are given you are prompted securely on the terminal (128-hex → private
    key, 64-hex → seed, otherwise mnemonic). Rewrites the wallet's coldkey
    files on disk and prompts for a new encryption password unless --no-password
    is given. When importing from JSON, the key type is read from the keystore;
    --crypto-type applies only to mnemonic/seed/private-key regeneration.
    Restore with the original --crypto-type and --type; either choice changes the address.
    """
    app_ctx: AppContext = ctx_of(ctx)
    warn_argv_secrets(
        app_ctx.output,
        {
            "--mnemonic": mnemonic,
            "--seed": seed,
            "--private-key": private_key,
            "--json-password": json_password,
        },
    )
    crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type, recovering=json_path is None)
    mnemonic, seed, private_key, json_keystore = _resolve_coldkey_source(
        app_ctx,
        mnemonic,
        seed,
        private_key,
        json_path,
        json_password,
        crypto,
    )
    confirm_wallet(app_ctx, help_text="Wallet to regenerate the coldkey in.", must_exist=False)
    try:
        wallet = wallets.regen_coldkey(
            mnemonic=mnemonic,
            seed=seed,
            private_key=private_key,
            json=json_keystore,
            name=app_ctx.wallet_name,
            path=app_ctx.wallet_path,
            use_password=not no_password,
            overwrite=overwrite,
            crypto_type=crypto,
        )
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    reported_crypto = wallet.coldkey.crypto_type if json_keystore else crypto
    app_ctx.output.wallet_detail(
        "regenerated coldkey",
        {
            "coldkey": app_ctx.wallet_name,
            "crypto_type": wallets.format_crypto_type(reported_crypto),
            "account_type": wallets.account_type_name(reported_crypto),
            "signing_scheme": wallets.signing_scheme_name(reported_crypto),
            **_address_fields(app_ctx, wallet.coldkeypub),
            "path": app_ctx.wallet_path,
        },
    )


@app.command("regen-hotkey", rich_help_panel=PANEL_SECURITY)
@with_globals
def regen_hotkey(
    ctx: typer.Context,
    mnemonic: str = typer.Option(
        None,
        "--mnemonic",
        help="Hotkey mnemonic. Prompted for securely if omitted.",
    ),
    seed: str = typer.Option(None, "--seed", help=_SEED_HELP),
    private_key: str = typer.Option(None, "--private-key", help=_PRIVATE_KEY_HELP),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
):
    """Regenerate a hotkey from a mnemonic, hex seed, or private key.

    Pass exactly one of --mnemonic, --seed, or --private-key; if none are given
    you are prompted securely on the terminal (128-hex → private key, 64-hex →
    seed, otherwise mnemonic). Rewrites the hotkey file (stored unencrypted)
    under the wallet path. The crypto type must match the one the key was
    created with, or the regenerated key will have a different address.
    """
    app_ctx: AppContext = ctx_of(ctx)
    warn_argv_secrets(
        app_ctx.output,
        {"--mnemonic": mnemonic, "--seed": seed, "--private-key": private_key},
    )
    crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type, recovering=True)
    mnemonic, seed, private_key = _resolve_key_secret(
        app_ctx, "Hotkey", mnemonic, seed, private_key, crypto
    )
    confirm_wallet(
        app_ctx,
        help_text="Wallet to regenerate the hotkey in.",
        must_exist=False,
        hotkey_help="Name for the regenerated hotkey.",
        hotkey_must_exist=False,
    )
    wallet = wallets.regen_hotkey(
        mnemonic=mnemonic,
        seed=seed,
        private_key=private_key,
        name=app_ctx.wallet_name,
        hotkey=app_ctx.hotkey_name,
        path=app_ctx.wallet_path,
        overwrite=overwrite,
        crypto_type=crypto,
    )
    app_ctx.output.wallet_detail(
        "regenerated hotkey",
        {
            "coldkey": app_ctx.wallet_name,
            "hotkey": app_ctx.hotkey_name,
            "crypto_type": wallets.format_crypto_type(crypto),
            "account_type": wallets.account_type_name(crypto),
            "signing_scheme": wallets.signing_scheme_name(crypto),
            **_address_fields(app_ctx, wallet.hotkeypub),
            "path": app_ctx.wallet_path,
        },
    )


@app.command("regen-coldkeypub", rich_help_panel=PANEL_SECURITY)
@with_globals
def regen_coldkey_pub(
    ctx: typer.Context,
    ss58: str = typer.Option(..., "--address", "--ss58", help="Receiving address of the coldkey."),
    public_key: Optional[str] = typer.Option(
        None, "--public-key", help="Hex public key; required only for a legacy ss58 address."
    ),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
):
    """Regenerate a coldkey public file from its complete receiving address.

    Writes only the coldkeypub file (no secret material), which is enough for
    watch-only operations like checking balances. The wallet cannot sign
    until the full coldkey is regenerated from its mnemonic or seed.
    Legacy ss58 addresses also require --public-key.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(app_ctx, help_text="Wallet to regenerate the coldkeypub in.", must_exist=False)
    crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type)
    try:
        crypto = _public_recovery_type(app_ctx, ss58, public_key, crypto)
        wallet = wallets.regen_coldkey_pub(
            ss58=ss58,
            public_key_hex=public_key,
            name=app_ctx.wallet_name,
            path=app_ctx.wallet_path,
            overwrite=overwrite,
            crypto_type=crypto,
        )
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    app_ctx.output.wallet_detail(
        "regenerated coldkeypub",
        {
            **_address_fields(app_ctx, wallet.coldkeypub),
            "crypto_type": wallets.format_crypto_type(crypto),
            "account_type": wallets.account_type_name(crypto),
            "signing_scheme": wallets.signing_scheme_name(crypto),
        },
    )


@app.command("regen-hotkeypub", rich_help_panel=PANEL_SECURITY)
@with_globals
def regen_hotkey_pub(
    ctx: typer.Context,
    ss58: str = typer.Option(..., "--address", "--ss58", help="Receiving address of the hotkey."),
    public_key: Optional[str] = typer.Option(
        None, "--public-key", help="Hex public key; required only for a legacy ss58 address."
    ),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
    crypto_type: str = typer.Option("sr25519", "--crypto-type", help=_CRYPTO_TYPE_HELP),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
):
    """Regenerate a hotkey public file from its complete receiving address.

    Writes only the hotkeypub file (no secret material). The hotkey cannot
    sign until the full hotkey is regenerated from its mnemonic or seed.
    Legacy ss58 addresses also require --public-key.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet to regenerate the hotkeypub in.",
        must_exist=False,
        hotkey_help="Name for the regenerated hotkeypub.",
        hotkey_must_exist=False,
    )
    crypto = _resolve_crypto_type(app_ctx, crypto_type, account_type)
    try:
        crypto = _public_recovery_type(app_ctx, ss58, public_key, crypto)
        wallet = wallets.regen_hotkey_pub(
            ss58=ss58,
            public_key_hex=public_key,
            name=app_ctx.wallet_name,
            hotkey=app_ctx.hotkey_name,
            path=app_ctx.wallet_path,
            overwrite=overwrite,
            crypto_type=crypto,
        )
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    app_ctx.output.wallet_detail(
        "regenerated hotkeypub",
        {
            **_address_fields(app_ctx, wallet.hotkeypub),
            "crypto_type": wallets.format_crypto_type(crypto),
            "account_type": wallets.account_type_name(crypto),
            "signing_scheme": wallets.signing_scheme_name(crypto),
        },
    )


@app.command(rich_help_panel=PANEL_OPS)
@with_unlock_globals
def sign(
    ctx: typer.Context,
    message: str = typer.Option(..., "--message", help="Message text to sign (utf-8)."),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Sign with the hotkey instead of the coldkey."
    ),
):
    """Sign a message with the wallet's coldkey (or hotkey).

    Signing with the coldkey requires unlocking it, so you may be prompted
    for the wallet password. The signature is printed as bare hex (no ``0x``)
    under the classic ``signed_message`` / ``signer_address`` field names so
    paste-into-verifier flows match old btcli. Checked with `btcli wallet verify`.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet that signs the message.",
        require_coldkey=not use_hotkey,
        allow_multisig=False,
    )
    try:
        # Resolve the actual signing key first. A stale companion file must
        # never supply another account's generation and expose an active key.
        keypair = wallets.signing_keypair(
            app_ctx.wallet(), "hotkey" if use_hotkey else "coldkey", **_unlock_options(app_ctx)
        )
        generation = None
        if keypair.crypto_type in wallets.CLASSICAL_HASHED_CRYPTO_TYPES:

            async def retired_generation(client):
                from ...hashed import descriptor_bytes

                block = await client.finalized_block()
                state = await client.query(
                    ("HashedAccounts", "Accounts"), [keypair.ss58_address], block=block
                )
                if state is None or descriptor_bytes(state["descriptor"]) != bytes(
                    keypair.hashed_descriptor
                ):
                    raise ValueError("hashed wallet is not registered on the selected chain")
                return int(state["generation"])

            generation = app_ctx.run(retired_generation)
        signed = wallets.sign_message_key(message, keypair, hashed_generation=generation)
    except (ValueError, OSError, WrongPasswordError) as error:
        _report_unlock_error(app_ctx, error)
    # Classic btcli field names + bare hex (no 0x).
    app_ctx.output.detail(
        "signed",
        {
            "signed_message": signed["signature"].removeprefix("0x"),
            "signer_address": signed["ss58"],
        },
    )


@app.command(rich_help_panel=PANEL_OPS)
@with_globals
def verify(
    ctx: typer.Context,
    message: str = typer.Option(..., "--message", help="The exact message that was signed."),
    signature: str = typer.Option(
        ..., "--signature", help="Hex signature (with or without a 0x prefix)."
    ),
    crypto_type: Optional[str] = typer.Option(
        None,
        "--crypto-type",
        help=(
            "Trusted signature scheme; required for bare SS58 addresses. "
            "Receiving addresses bind it."
        ),
    ),
    account_type: Optional[str] = typer.Option(None, "--type", help=_ACCOUNT_TYPE_HELP),
    ss58: str = typer.Option(..., "--ss58", help="Address the message was signed with."),
):
    """Verify a message signature against an address."""
    app_ctx: AppContext = ctx_of(ctx)
    try:
        if (
            crypto_type is not None
            and account_type is None
            and crypto_type.strip().lower()
            in (
                "sr",
                "sr25519",
                "ed",
                "ed25519",
                "ms",
                "ml-dsa",
                "falcon512",
                "falcon1024",
                "falcon-512",
                "falcon-1024",
            )
        ):
            # A receiving address commits to its mode. Bare addresses instead
            # use the creation default; legacy rotating accounts require --type.
            recipient = parse_recipient(ss58)
            account_type = (
                wallets.Keypair.from_hashed_descriptor(recipient.descriptor).account_type
                if recipient.descriptor is not None
                else "standard"
            )
        trusted_type = (
            _resolve_crypto_type(app_ctx, crypto_type or "sr25519", account_type)
            if crypto_type is not None or account_type is not None
            else None
        )
        ok = wallets.verify_message(
            message,
            signature,
            ss58,
            trusted_type,
        )
    except (ValueError, TypeError) as error:
        app_ctx.output.error(f"invalid signature or address: {error}")
        raise typer.Exit(1)
    app_ctx.output.detail(None, {"valid": ok, "ss58": ss58})
    if not ok:
        raise typer.Exit(1)


@app.command(rich_help_panel=PANEL_OPS)
@with_globals
def encrypt(
    ctx: typer.Context,
    message: str = typer.Option(..., "--message", help="Message text to encrypt (utf-8)."),
    recipient: str = typer.Option(
        ...,
        "--recipient",
        help="Recipient ss58 address. Must be an ed25519 key; sr25519 keys "
        "cannot receive encrypted messages.",
    ),
):
    """Encrypt a message for a recipient (ED25519)."""
    app_ctx: AppContext = ctx_of(ctx)
    try:
        result = wallets.encrypt_message(message, recipient)
    except ValueError as error:
        app_ctx.output.error(
            str(error),
            note="only ed25519 keys can receive encrypted messages; sr25519 public "
            "keys cannot be converted to X25519",
            help="ask the recipient for an ed25519 address, e.g. from a key created "
            "with `--crypto-type ed25519` (`btcli wallet list` shows each key's scheme)",
        )
        raise typer.Exit(1)
    app_ctx.output.detail("encrypted", result)


@app.command(rich_help_panel=PANEL_OPS)
@with_unlock_globals
def decrypt(
    ctx: typer.Context,
    ciphertext: str = typer.Option(..., "--ciphertext", help="0x-hex ciphertext."),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Decrypt with the hotkey instead of the coldkey."
    ),
    copy: bool = typer.Option(
        False,
        "--copy",
        help="Copy the decrypted message to the clipboard instead of printing it "
        "(keeps secrets out of terminal scrollback).",
    ),
):
    """Decrypt a message with the wallet key.

    Uses the coldkey by default, which requires unlocking it (you may be
    prompted for the wallet password). The decrypted plaintext is printed to
    the terminal, or copied to the clipboard with --copy.
    """
    app_ctx: AppContext = ctx_of(ctx)
    if copy and app_ctx.output.json_mode:
        app_ctx.output.error(
            "`--copy` does not apply in --json mode",
            help="drop --copy; JSON output prints the decrypted message",
        )
        raise typer.Exit(2)
    confirm_wallet(
        app_ctx,
        help_text="Wallet that decrypts the message.",
        require_coldkey=not use_hotkey,
        allow_multisig=False,
    )
    try:
        plaintext = wallets.decrypt_message(
            ciphertext,
            name=app_ctx.wallet_name,
            hotkey=app_ctx.hotkey_name,
            path=app_ctx.wallet_path,
            use_hotkey=use_hotkey,
            **_unlock_options(app_ctx),
        )
    except Exception as error:
        app_ctx.output.error(f"decryption failed: {error}")
        raise typer.Exit(1)
    if copy and copy_secret_to_clipboard(app_ctx.output, plaintext, "decrypted message"):
        return
    app_ctx.output.detail("decrypted", {"message": plaintext})


@app.command("unlock", rich_help_panel=PANEL_OPS)
@with_unlock_globals
def unlock_wallet(ctx: typer.Context):
    """Unlock the configured wallet's coldkey (prompts for the password on a terminal)."""
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(app_ctx, help_text="Wallet to unlock.", allow_multisig=False)
    wallet = app_ctx.wallet()
    if not wallet.coldkey_file.is_encrypted():
        app_ctx.output.wallet_detail(
            "unlock",
            {
                "wallet": app_ctx.wallet_name,
                "encrypted": False,
                **_address_fields(app_ctx, wallet.coldkeypub),
            },
        )
        return
    try:
        password = wallets.resolve_wallet_password(wallet, **_unlock_options(app_ctx))
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    if password is None and not interactive(app_ctx):
        app_ctx.output.error(
            "no password source available",
            help=(
                "pass --macos-password, --keychain-password, or --wallet-password-file, "
                "or run on a terminal to be prompted"
            ),
        )
        raise typer.Exit(1)
    prompted = password is None
    keypair = None
    for attempts_left in (2, 1, 0):
        if password is None:
            password = masked_input(f"password for wallet {app_ctx.wallet_name!r}: ")
        try:
            keypair = wallets.signing_keypair(
                wallet,
                "coldkey",
                password=password,
                macos_prompt=app_ctx.macos_password,
                keychain=app_ctx.keychain_password,
            )
            break
        except (ValueError, OSError, WrongPasswordError) as error:
            if prompted and _is_wrong_password(error) and attempts_left:
                app_ctx.output.error("wrong password")
                password = None
                continue
            _report_unlock_error(app_ctx, error)
    app_ctx.output.wallet_detail(
        "unlocked",
        {
            "wallet": app_ctx.wallet_name,
            "encrypted": True,
            **_address_fields(app_ctx, keypair),
        },
    )


@keychain_app.command("save")
@with_globals
def keychain_save(ctx: typer.Context):
    """Save the wallet coldkey password in macOS Keychain (prompts via native dialog).

    Stores the password in your login Keychain so later commands can unlock
    the coldkey with --keychain-password instead of prompting. Anyone with
    access to your logged-in macOS session can use the stored password.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet whose coldkey password to save.",
        require_coldkey=False,
        allow_multisig=False,
    )
    if not macos_password.is_macos():
        app_ctx.output.error("macOS Keychain is only available on darwin")
        raise typer.Exit(1)
    try:
        password = macos_password.prompt_password(
            title=f"Save {app_ctx.wallet_name} coldkey password",
            message=(
                f"Enter the password for wallet {app_ctx.wallet_name!r}. "
                "It will be stored in your macOS Keychain."
            ),
        )
        macos_password.keychain_save(app_ctx.wallet_name, password)
    except (ValueError, OSError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    app_ctx.output.detail(
        "saved keychain password",
        {
            "wallet": app_ctx.wallet_name,
            "service": macos_password.KEYCHAIN_SERVICE,
            "account": macos_password.keychain_account(app_ctx.wallet_name),
        },
    )


@keychain_app.command("show")
@with_globals
def keychain_show(ctx: typer.Context):
    """Check whether a coldkey password is stored in macOS Keychain."""
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet whose keychain entry to check.",
        require_coldkey=False,
        allow_multisig=False,
    )
    if not macos_password.is_macos():
        app_ctx.output.error("macOS Keychain is only available on darwin")
        raise typer.Exit(1)
    stored = macos_password.keychain_load(app_ctx.wallet_name) is not None
    app_ctx.output.detail(
        "keychain",
        {
            "wallet": app_ctx.wallet_name,
            "service": macos_password.KEYCHAIN_SERVICE,
            "stored": stored,
        },
    )


@keychain_app.command("delete")
@with_globals
def keychain_delete(ctx: typer.Context):
    """Remove the wallet coldkey password from macOS Keychain."""
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(
        app_ctx,
        help_text="Wallet whose keychain entry to remove.",
        require_coldkey=False,
        allow_multisig=False,
    )
    if not macos_password.is_macos():
        app_ctx.output.error("macOS Keychain is only available on darwin")
        raise typer.Exit(1)
    existed = macos_password.keychain_delete(app_ctx.wallet_name)
    app_ctx.output.detail(
        "deleted keychain password",
        {"wallet": app_ctx.wallet_name, "existed": existed},
    )


@app.command("show", rich_help_panel=PANEL_INFO)
@with_globals
def show_wallet(
    ctx: typer.Context,
    offline: bool = typer.Option(
        False, "--offline", help="Show public addresses without checking on-chain registration."
    ),
):
    """Show public addresses and finalized registration on the selected network."""
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(app_ctx, help_text="Wallet to show.")
    # Same precedence as the write path: `-w <multisig>` means the multisig
    # account. There are no local key files to show — render the saved signer
    # set and its derived account instead.
    entry = cfg.get_multisig(app_ctx.wallet_name)
    if entry is not None:
        detail = {
            "multisig_address": app_ctx._saved_multisig_address(app_ctx.wallet_name),
            "threshold": entry["threshold"],
            "signatories": entry["signatories"],
        }
        if entry.get("note"):
            detail["note"] = entry["note"]
        app_ctx.output.detail(app_ctx.wallet_name, detail)
        return
    wallet = app_ctx.wallet()
    # Partial wallets are legitimate (Vault companions carry only
    # coldkeypub.txt; some wallets have no hotkey named like -H): show what
    # exists and say what is missing instead of failing on the first absence.
    detail: dict[str, Any] = {}
    public_records: dict[str, dict[str, Any]] = {}
    try:
        coldkey = wallet_addresses.public_key_from_file(wallet.coldkeypub_file.path)
        public_records["coldkey"] = _address_fields(app_ctx, coldkey)
        detail["coldkey_crypto_type"] = wallets.format_crypto_type(coldkey.crypto_type)
        detail["coldkey_account_type"] = wallets.account_type_name(coldkey.crypto_type)
        detail["coldkey_signing_scheme"] = wallets.signing_scheme_name(coldkey.crypto_type)
    except Exception as error:
        detail["coldkey"] = f"unavailable ({error})"
    detail["hotkey"] = app_ctx.hotkey_name
    try:
        try:
            hotkey = wallet_addresses.public_key_from_file(wallet.hotkeypub_file.path)
        except FileNotFoundError:
            # Older wallets may keep public metadata only in the hotkey file.
            # Never decrypt it or derive a private key to display an address.
            hotkey = wallet_addresses.public_key_from_file(wallet.hotkey_file.path)
        public_records["hotkey"] = _address_fields(app_ctx, hotkey)
        detail["hotkey_crypto_type"] = wallets.format_crypto_type(hotkey.crypto_type)
        detail["hotkey_account_type"] = wallets.account_type_name(hotkey.crypto_type)
        detail["hotkey_signing_scheme"] = wallets.signing_scheme_name(hotkey.crypto_type)
    except Exception as error:
        detail["hotkey"] = f"{app_ctx.hotkey_name} — unavailable ({error})"
    wallet_addresses.check_registration(app_ctx, list(public_records.values()), offline=offline)
    for role, record in public_records.items():
        detail.update({f"{role}_{key}": value for key, value in record.items()})
    detail["path"] = app_ctx.wallet_path
    if not {"coldkey_ss58", "hotkey_ss58", "coldkey_address", "hotkey_address"}.intersection(
        detail
    ):
        app_ctx.output.error(
            f"wallet {app_ctx.wallet_name!r} has no readable keys",
            note=detail.get("coldkey"),
        )
        raise typer.Exit(1)
    app_ctx.output.wallet_detail(app_ctx.wallet_name, detail)


@app.command("list", rich_help_panel=PANEL_INFO)
@with_globals
def list_wallets(
    ctx: typer.Context,
    offline: bool = typer.Option(
        False, "--offline", help="Show public addresses without checking on-chain registration."
    ),
):
    """List wallets on disk, saved multisigs, the address book, and the proxy book."""
    app_ctx: AppContext = ctx_of(ctx)
    coldkeys = wallets.list_wallets_detailed(app_ctx.wallet_path)

    def listed_key(name, hotkey=None):
        unavailable = {
            "ss58": None,
            "crypto_type": "unknown",
            "account_type": None,
            "signing_scheme": None,
            "error": "public key unavailable: invalid, incompatible, or unreadable keyfile",
        }
        wallet = wallets.open_wallet(
            name=name, hotkey=hotkey or "default", path=app_ctx.wallet_path
        )
        public_path = Path((wallet.hotkeypub_file if hotkey else wallet.coldkeypub_file).path)
        legacy_hotkey = hotkey is not None and not public_path.exists()
        if legacy_hotkey:
            public_path = Path(wallet.hotkey_file.path)
        try:
            if keyfile_data_is_encrypted(public_path.read_bytes()):
                if hotkey and not legacy_hotkey:
                    return unavailable
                return {
                    **{key: value for key, value in unavailable.items() if key != "error"},
                    "encrypted": True,
                    "note": "encrypted key; public address unavailable",
                }
            # Classify only after public-key validation, including compatibility
            # cryptoType strings. Display headers must never select a path that
            # skips receiving-descriptor validation or registration status.
            public = wallet_addresses.public_key_from_file(public_path)
            if legacy_hotkey and public.crypto_type in wallets.REGISTERED_CRYPTO_TYPES:
                return unavailable
            return {
                "crypto_type": wallets.format_crypto_type(public.crypto_type),
                "account_type": wallets.account_type_name(public.crypto_type),
                "signing_scheme": wallets.signing_scheme_name(public.crypto_type),
                **_address_fields(app_ctx, public),
            }
        except (KeyfileError, OSError, ValueError):
            return unavailable

    records = [
        {
            "coldkey": ck.name,
            **listed_key(ck.name),
            "hotkeys": [
                {
                    "name": hk.name,
                    **listed_key(ck.name, hk.name),
                }
                for hk in ck.hotkeys
            ],
        }
        for ck in coldkeys
    ]
    wallet_addresses.check_registration(
        app_ctx, [key for ck in records for key in (ck, *ck["hotkeys"])], offline=offline
    )
    multisig_entries = cfg.load_multisigs()
    multisigs = ms_helpers.multisig_list_records(app_ctx, entries=multisig_entries)
    app_ctx.output.wallet_list(
        app_ctx.wallet_path,
        records,
        multisigs=multisigs,
        addresses=cfg.load_addresses(),
        proxies=cfg.load_proxies(),
    )


@app.command("balance", rich_help_panel=PANEL_INFO)
@with_globals
def wallet_balance(
    ctx: typer.Context,
    address: Optional[str] = typer.Argument(
        None,
        help="Coldkey ss58 address, a local wallet name, or an address-book / "
        "saved multisig name. Defaults to the configured wallet's coldkey.",
    ),
    all_wallets: bool = typer.Option(
        False,
        "--all",
        "-a",
        help="Show balances for every wallet under --wallet-path and every saved multisig.",
    ),
    sort_by: Optional[str] = typer.Option(
        None,
        "--sort",
        help="When using --all: name, free, alpha, beta, or total (default: total, largest first).",
    ),
    show_empty: bool = typer.Option(
        False,
        "--empty",
        help="Also show wallets with zero free balance and zero stake. "
        "JSON always includes every wallet.",
    ),
):
    """Show free TAO and stake marked to TAO at spot prices (excludes slippage/fees)."""
    app_ctx: AppContext = ctx_of(ctx)
    if all_wallets:
        coldkeys = list_coldkeys(app_ctx.wallet_path)
        # Saved multisigs are accounts too: derive each address offline and
        # query it alongside the local coldkeys in the same batched fetch.
        multisig_accounts = ms_helpers.saved_multisig_accounts(app_ctx)
        if not coldkeys and not multisig_accounts:
            app_ctx.output.error(f"no wallets found in {app_ctx.wallet_path}")
            raise typer.Exit(1)

        async def _all(client):
            return await wallet_balance_rows(client, [*coldkeys, *multisig_accounts])

        rows_data = app_ctx.run(_all)
        multisig_by_name = dict(multisig_accounts)
        for r in rows_data:
            is_multisig = multisig_by_name.get(r["wallet"]) == r["coldkey"]
            r["kind"] = "multisig" if is_multisig else "wallet"
        key_map = {
            "name": lambda r: wallets.natural_name_key(r["wallet"]),
            "free": lambda r: r["free_tao"],
            "alpha": lambda r: r["stake_value_tao"],
            "beta": lambda r: r["beta_value_tao"],
            "total": lambda r: r["total_value_tao"],
            # Former column names, kept as sort aliases.
            "stake-value": lambda r: r["stake_value_tao"],
            "total-value": lambda r: r["total_value_tao"],
        }
        if sort_by is not None and sort_by not in key_map:
            app_ctx.output.error(
                f"unknown sort key {sort_by!r}",
                help="use: name, free, alpha, beta, or total",
            )
            raise typer.Exit(1)
        chosen = sort_by or "total"
        rows_data.sort(key=key_map[chosen], reverse=chosen != "name")

        shown = rows_data if show_empty else [r for r in rows_data if r["total_value_tao"] > 0]
        hidden = len(rows_data) - len(shown)

        def _amount(display: Balance) -> str:
            return "—" if display.rao == 0 else format_balance(display)

        table_rows = [
            [
                r["wallet"] + (" (multisig)" if r["kind"] == "multisig" else ""),
                _amount(r["free"]),
                _amount(r["stake_value"]),
                _amount(r["beta_value"]),
                _amount(r["total_value"]),
                r["coldkey"],
            ]
            for r in shown
        ]
        # Several wallet names can point at the same coldkey (regens, backups);
        # count each coldkey once so the total is real funds, not row math.
        by_coldkey = {r["coldkey"]: r for r in rows_data}
        grand_total = Balance(sum(int(r["total_value"].rao) for r in by_coldkey.values()))
        duplicates = len(rows_data) - len(by_coldkey)
        footer = (
            f"[bold]total[/bold] {format_balance(grand_total)}  "
            "[dim](alpha at spot; beta realizable"
        )
        if duplicates:
            footer += f"; {duplicates} duplicate-coldkey wallets counted once"
        footer += ")[/dim]"
        app_ctx.output.columns(
            "wallet balances (alpha stake at spot; beta = claimable root dividends)",
            ["name", "free (TAO)", "alpha (TAO)", "beta (TAO)", "total (TAO)", "coldkey"],
            table_rows,
            rows_data,
            right_align={1, 2, 3, 4},
            footer=footer,
        )
        if hidden:
            app_ctx.output.message(
                f"[dim]{hidden} empty wallets hidden — pass --empty to show[/dim]"
            )
        return

    resolved = app_ctx.resolve_address("coldkey_ss58", address)
    # Label the row with the name that was actually queried, not the configured
    # wallet, when a positional name (wallet, book, or multisig) was given.
    label = (
        address
        if address is not None and not wallets.is_bittensor_address(address)
        else app_ctx.wallet_name
    )
    row = app_ctx.run(lambda client: wallet_balance_row(client, label, resolved))
    app_ctx.output.detail(
        None,
        human_balance_fields(row),
        json_fields=row,
        docs=[
            query_docs_url("stake_value_for_coldkey"),
            query_docs_url("root_basket_portfolio"),
            query_docs_url("root_basket_owed"),
        ],
    )


@app.command("overview", rich_help_panel=PANEL_INFO)
@with_globals
def wallet_overview(
    ctx: typer.Context,
    all_wallets: bool = typer.Option(False, "--all", "-a", help="Overview for every wallet."),
    netuid: Optional[int] = typer.Option(None, "--netuid", help="Filter to one subnet."),
    show_dust: bool = typer.Option(
        False,
        "--dust",
        help="Also show dust subnets and positions (spot value < τ0.001). "
        "JSON always includes every position.",
    ),
):
    """Show free TAO and per-subnet stake for a wallet (or all wallets with --all).

    Positions whose hotkey is registered on the subnet show the hotkey's UID
    there. Zero-stake registrations are omitted — use `wallet registrations`
    to list every local hotkey and where it is registered.

    Root positions still list principal only. Accrued basket yield is a
    separate line (``auto-claim is off → btcli root claim``).
    """
    app_ctx: AppContext = ctx_of(ctx)
    if all_wallets:
        targets = list_coldkeys(app_ctx.wallet_path)
        if not targets:
            app_ctx.output.error(f"no wallets found in {app_ctx.wallet_path}")
            raise typer.Exit(1)
    else:
        targets = [(app_ctx.wallet_name, app_ctx.resolve_address("coldkey_ss58", None))]
    known_names = local_address_names(app_ctx.wallet_path)

    async def _fetch(client):
        rows, valuations, lock_ctx, uids = await wallet_overview_rows(
            client, targets, netuid=netuid
        )
        unnamed = [
            s["hotkey"] for row in rows for s in row["stakes"] if s["hotkey"] not in known_names
        ]
        for locks_by_netuid, _ in lock_ctx.values():
            for lock in locks_by_netuid.values():
                if lock["hotkey"] not in known_names:
                    unnamed.append(lock["hotkey"])
        return rows, valuations, lock_ctx, uids, await chain_identity_names(client, unnamed)

    rows, valuations, lock_ctx, uids, identity_names = app_ctx.run(_fetch)
    out = app_ctx.output
    if out.json_mode:
        out.value(rows)
        return

    if not all_wallets:
        row = rows[0]
        fields = {
            "wallet": f"{row['wallet']} ({row['coldkey']})",
            "free": row["free"],
            "stake_value": f"{row['stake_value']}  (spot, excl. slippage/fees)",
        }
        if row["locked_subnets"]:
            fields["locked_value"] = (
                f"{row['locked_value']}  (conviction-locked; part of stake_value)"
            )
        accrued, staked = row.get("accrued_basket_yield"), row.get("root_staked")
        if accrued is not None and staked is not None and has_root_yield_context(accrued, staked):
            fields["accrued_basket_yield"] = format_root_yield_value(accrued, staked)
        out.detail(None, fields)
        out.message("")

    groups = []
    for name, ss58 in targets:
        wallet_groups = netuid_groups(
            filter_stakes(valuations[ss58].positions, netuid),
            valuations[ss58],
            known_names,
            identity_names,
            {"wallet": name} if all_wallets else None,
            uids=uids,
        )
        locks_by_netuid, availability_by_netuid = lock_ctx[ss58]
        annotate_stake_groups_with_locks(
            wallet_groups, locks_by_netuid, availability_by_netuid, known_names, identity_names
        )
        groups.extend(wallet_groups)
    shown, dust = (groups, []) if show_dust else split_dust(groups)
    total = Balance(
        sum(
            valuations[ss58].spot_value(position.stake).rao
            for _, ss58 in targets
            for position in filter_stakes(valuations[ss58].positions, netuid)
        )
    )
    records = [
        {"wallet": row["wallet"], "coldkey": row["coldkey"], **stake}
        for row in rows
        for stake in row["stakes"]
    ]
    out.stake_list(
        STAKE_LIST_TITLE,
        shown,
        records,
        total,
        root_yield=combine_root_yields(
            [
                (
                    row["accrued_basket_yield"],
                    row["root_staked"],
                )
                for row in rows
            ]
        ),
    )
    if dust:
        out.message(dust_note(dust))


def _registration_targets(
    app_ctx: AppContext, all_wallets: bool
) -> list[tuple[str, str, list[tuple[str, str]]]]:
    """``(wallet, coldkey_ss58, [(hotkey_name, hotkey_ss58)])`` for the selected
    wallet, or for every wallet on disk with ``--all``."""
    listed = list_wallets_with_hotkeys(app_ctx.wallet_path)
    if all_wallets:
        if not listed:
            app_ctx.output.error(f"no wallets found in {app_ctx.wallet_path}")
            raise typer.Exit(1)
        return listed
    targets = [row for row in listed if row[0] == app_ctx.wallet_name]
    if targets:
        return targets
    ss58 = app_ctx.resolve_address("coldkey_ss58", None)
    if ss58 is None:
        app_ctx.output.error(f"no coldkey found for wallet {app_ctx.wallet_name!r}")
        raise typer.Exit(1)
    return [(app_ctx.wallet_name, ss58, [])]


@app.command("registrations", rich_help_panel=PANEL_INFO)
@with_globals
def wallet_registrations(
    ctx: typer.Context,
    all_wallets: bool = typer.Option(False, "--all", "-a", help="Registrations for every wallet."),
    netuid: Optional[int] = typer.Option(None, "--netuid", help="Filter to one subnet."),
):
    """List every local hotkey and where it is registered, including zero-stake UIDs.

    `wallet overview` only shows a UID when that hotkey also has stake on the
    subnet. This command lists every hotkey on disk (and any extra hotkeys the
    coldkey owns on chain) and every subnet it holds a UID on. `btcli overview`
    adds each UID's stake, emission, incentive and dividends.
    """
    app_ctx: AppContext = ctx_of(ctx)
    targets = _registration_targets(app_ctx, all_wallets)
    rows = app_ctx.run(lambda client: wallet_registration_rows(client, targets, netuid=netuid))
    out = app_ctx.output
    if out.json_mode:
        out.value(rows)
        return

    table_rows: list[list[object]] = []
    for row in rows:
        for hotkey in row["hotkeys"]:
            out.classify_address(hotkey["hotkey"], "hotkey")
            if hotkey["name"]:
                out.name_address(hotkey["hotkey"], hotkey["name"])
            label = hotkey["name"] or "—"
            slots = hotkey["registrations"] or [{"netuid": "—", "uid": "—"}]
            for slot in slots:
                cells = [label, slot["netuid"], slot["uid"], hotkey["hotkey"]]
                if all_wallets:
                    cells.insert(0, row["wallet"])
                table_rows.append(cells)

    n_hotkeys = sum(len(row["hotkeys"]) for row in rows)
    n_regs = sum(len(hk["registrations"]) for row in rows for hk in row["hotkeys"])
    columns = (
        ["wallet", "hotkey", "netuid", "uid", "hotkey_ss58"]
        if all_wallets
        else ["hotkey", "netuid", "uid", "hotkey_ss58"]
    )
    uid_col = 3 if all_wallets else 2
    netuid_col = 2 if all_wallets else 1
    title = "wallet registrations"
    if netuid is not None:
        title = f"{title} — netuid {netuid}"
    out.columns(
        title,
        columns,
        table_rows,
        right_align={netuid_col, uid_col},
        footer=(
            f"[dim]{n_hotkeys} hotkey{'s' if n_hotkeys != 1 else ''}  ·  "
            f"{n_regs} registration{'s' if n_regs != 1 else ''}[/dim]"
        ),
    )


# (header, right-justified) in display order; `btcli overview` adds a wallet
# column after uid when it covers more than one wallet. The unnamed last column
# is the subnet's token symbol: it ends the row so a right-to-left symbol
# (ת, ش) cannot make a bidi terminal reorder the amounts before it.
_NEURON_COLUMNS = (
    ("subnet", False),
    ("uid", True),
    ("hotkey", False),
    ("active", False),
    ("stake (α)", True),
    ("incentive", True),
    ("emission (α)", True),
    ("dividends", True),
    ("vpermit", False),
    ("updated", True),
    ("", False),
)


def _age(blocks: Optional[int]) -> str:
    """Blocks as a short time span at 12 s per block: ``8m ago``, ``3.1h ago``,
    ``15.6d ago``; ``never`` when the UID has not updated."""
    if blocks is None:
        return "never"
    seconds = blocks * BLOCKTIME
    if seconds < 3600:
        return f"{max(1, round(seconds / 60))}m ago"
    if seconds < 86400:
        return f"{seconds / 3600:.1f}h ago"
    return f"{seconds / 86400:.1f}d ago"


def _neuron_cells(slot: dict[str, Any]) -> list[str]:
    """The ``active`` … ``updated`` cells of one registration (dashes when the
    neuron's numbers could not be read)."""
    if slot["stake"] is None:
        return ["—"] * 7
    return [
        "yes" if slot["active"] else "—",
        f"{slot['stake_alpha']:,.4f}",
        f"{slot['incentive']:.4f}",
        f"{slot['emission_alpha']:,.4f}",
        f"{slot['dividends']:.4f}",
        "yes" if slot["validator_permit"] else "—",
        _age(slot["blocks_since_update"]),
    ]


# Registered at the top level as `btcli overview` (see main.py); it lives here
# with the wallet commands whose wallet selection and registration reads it uses.
@with_globals
def neuron_overview(
    ctx: typer.Context,
    all_wallets: bool = typer.Option(
        False, "--all", "-a", help="Every wallet on disk, even when -w names one."
    ),
    netuid: Optional[int] = typer.Option(None, "--netuid", help="Only this subnet."),
):
    """Show every UID your hotkeys hold, with stake, emission, incentive and dividends.

    Covers every wallet on disk unless `-w` names one. One table, grouped by
    subnet, for the UIDs `wallet registrations` lists: activity, alpha stake,
    incentive, emission per tempo, dividends, validator permit, and time since
    the UID last updated, all read at one block. `--netuid` shows a single
    subnet. `wallet overview` is the stake portfolio; `subnets metagraph` shows
    every neuron on a subnet.
    """
    app_ctx: AppContext = ctx_of(ctx)
    every_wallet = all_wallets or not app_ctx.wallet_given
    targets = _registration_targets(app_ctx, every_wallet)
    rows, block = app_ctx.run(lambda client: wallet_neuron_rows(client, targets, netuid=netuid))
    out = app_ctx.output
    if out.json_mode:
        out.value(rows)
        return

    layout = list(_NEURON_COLUMNS)
    if every_wallet:
        layout.insert(2, ("wallet", False))
    columns = [name for name, _ in layout]
    neurons = sorted(
        (
            (slot["netuid"], slot["uid"], row["wallet"], hotkey, slot)
            for row in rows
            for hotkey in row["hotkeys"]
            for slot in hotkey["registrations"]
        ),
        key=lambda item: (item[0], item[1]),
    )
    table_rows: list[list[object]] = []
    previous: Optional[int] = None
    for subnet, uid, wallet_name, hotkey, slot in neurons:
        out.classify_address(hotkey["hotkey"], "hotkey")
        if hotkey["name"]:
            out.name_address(hotkey["hotkey"], hotkey["name"])
        # The subnet labels the first row of its group only. Pass Rich Text
        # directly so on-chain subnet names keep explorer links without
        # triggering automatic OSC-8 external URL linkification.
        label: object = "" if subnet == previous else out.subnet_text(subnet, symbol=False)
        previous = subnet
        cells: list[object] = [
            label,
            uid,
            hotkey["name"] or f"{hotkey['hotkey'][:8]}…",
            *_neuron_cells(slot),
            Text(_bidi_isolate(out.unit(subnet)), style="dim"),
        ]
        if every_wallet:
            cells.insert(2, wallet_name)
        table_rows.append(cells)

    title = "overview" if netuid is None else f"overview — netuid {netuid}"
    if not table_rows:
        out.columns(title, columns, [])
        return
    n_subnets = len({subnet for subnet, *_ in neurons})
    footer = (
        f"[dim]{len(table_rows)} neuron{'s' if len(table_rows) != 1 else ''}  ·  "
        f"{n_subnets} subnet{'s' if n_subnets != 1 else ''}  ·  block {block:,}\n"
        "α is each subnet's own alpha (symbol at the row end) · emission is per tempo[/dim]"
    )
    out.columns(
        title,
        columns,
        table_rows,
        right_align={i for i, (_, right) in enumerate(layout) if right},
        footer=footer,
    )


# The indexer behind `wallet history`. The SubQuery indexer btcli used is dead
# (404 since ~2024; btcli disabled its history command over it), so this uses
# the API that powers taomarketcap.com's coldkey transfer pages instead. It is
# unauthenticated and only indexes mainnet.
_TRANSFERS_API = "https://api.taomarketcap.com/internal/v1/transactions/transfers/"


def _fetch_transfers(owner: str, limit: int) -> list[dict[str, Any]]:
    """Page through the indexer, newest first, until ``limit`` transfers."""
    results: list[dict[str, Any]] = []
    query = urllib.parse.urlencode({"coldkey": owner, "limit": min(limit, 200)})
    url: Optional[str] = f"{_TRANSFERS_API}?{query}"
    while url and len(results) < limit:
        request = urllib.request.Request(url, headers={"Accept": "application/json"})
        with urllib.request.urlopen(request, timeout=30) as response:
            body = json.loads(response.read())
        results.extend(body.get("results", []))
        url = body.get("next")
        # The API writes its pagination links with an http:// scheme.
        if url and url.startswith("http://"):
            url = "https://" + url[len("http://") :]
    return results[:limit]


def _transfer_record(owner: str, raw: dict[str, Any]) -> dict[str, Any]:
    """Normalize one indexer row into the record shape the renderer expects."""
    sender, receiver = raw.get("from_coldkey"), raw.get("to_coldkey")
    if sender == receiver:
        direction = "self"
    elif sender == owner:
        direction = "out"
    else:
        direction = "in"
    netuid = raw.get("to_netuid") if direction == "in" else raw.get("from_netuid")
    return {
        "block_number": raw.get("block_number"),
        "extrinsic_idx": raw.get("extrinsic_idx"),
        "timestamp": raw.get("timestamp"),
        "amount_rao": raw.get("amount"),
        "netuid": netuid,
        "from": sender,
        "to": receiver,
        "direction": direction,
        "success": bool(raw.get("success")),
        "tao_price_usd": raw.get("tao_price_usd"),
    }


@app.command("history", rich_help_panel=PANEL_INFO)
@with_globals
def wallet_history(
    ctx: typer.Context,
    coldkey_ss58: Optional[str] = typer.Option(
        None, address_cli_name("coldkey_ss58"), help=ss58_param_help("coldkey_ss58")
    ),
    limit: int = typer.Option(50, "--limit", help="Max transfers to show (newest first)."),
):
    """Show recent transfers for a coldkey (TaoMarketCap indexer, mainnet only).

    Privacy note: the queried coldkey address is sent to the third-party
    TaoMarketCap indexer (api.taomarketcap.com) to look up its transfers.
    """
    app_ctx: AppContext = ctx_of(ctx)
    try:
        label, _ = resolve_endpoint(app_ctx.network)
    except ValueError:
        label = app_ctx.network
    if label not in ("finney", "archive"):
        app_ctx.output.error(
            f"transfer history is not indexed for network {label!r}",
            note="the indexer (taomarketcap.com) only tracks mainnet (finney)",
        )
        raise typer.Exit(1)
    owner = parse_recipient(app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)).account
    try:
        raw_rows = _fetch_transfers(owner, limit)
    except (OSError, ValueError) as error:
        app_ctx.output.error(
            f"could not fetch transfer history: {error}",
            note="history comes from the taomarketcap.com indexer, which may be unavailable",
        )
        raise typer.Exit(1)

    # Teach the renderer every local name it might print: wallet coldkeys and
    # address-book contacts (counterparties render as "name (ss58)").
    for name, ss58 in list_coldkeys(app_ctx.wallet_path):
        app_ctx.output.name_address(ss58, name)
        app_ctx.output.classify_address(ss58, "coldkey")
    for entry in cfg.load_addresses():
        app_ctx.output.name_address(entry.get("address"), entry.get("name"))
        app_ctx.output.classify_address(entry.get("address"), "coldkey")

    records = [_transfer_record(owner, raw) for raw in raw_rows]
    owner_label = app_ctx.output.address_names.get(owner)
    title = f"transfer history — {f'{owner_label} ({owner})' if owner_label else owner}"
    app_ctx.output.transfer_history(title, records)


def _is_loopback_host(host: Optional[str]) -> bool:
    if not host:
        return False
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


@app.command("authority-keys", rich_help_panel=PANEL_SECURITY)
@with_globals
def generate_authority_keys(
    ctx: typer.Context,
    account: str = typer.Option(
        ...,
        "--account",
        help="Payout SS58 account (or 0x 32-byte AccountId) bound into both proofs of possession.",
    ),
    key_type: str = typer.Option("ml-dsa-44", "--type"),
    suri: Optional[str] = typer.Option(
        None,
        "--suri",
        help="Optional development secret URI; omit to generate in the node keystore.",
    ),
    suri_stdin: bool = typer.Option(
        False,
        "--suri-stdin",
        help="Read an optional development secret URI from stdin instead of argv.",
    ),
):
    """Generate tagged Aura/GRANDPA keys and account-bound proofs on a trusted validator node."""
    app_ctx: AppContext = ctx_of(ctx)
    if not isinstance(suri_stdin, bool):
        suri_stdin = bool(suri_stdin.default)
    account = account.strip()
    if not account:
        app_ctx.output.error("--account is required")
        raise typer.Exit(2)
    try:
        if account.lower().startswith("0x"):
            raw_account = bytes.fromhex(account[2:])
            if len(raw_account) != 32:
                raise ValueError("0x account must be 32 bytes")
        else:
            from ...sp_core import ss58_decode

            ss58_decode(account)
    except ValueError as error:
        app_ctx.output.error(f"invalid --account: {error}")
        raise typer.Exit(2)
    schemes = {
        "ml-dsa-44": (2, 1312, 2420),
        "ml-dsa-65": (3, 1952, 3309),
        "ml-dsa-87": (4, 2592, 4627),
        "slh-dsa-shake-128s": (1, 32, 7856),
    }
    if key_type not in schemes:
        app_ctx.output.error(
            "--type must be ml-dsa-44, ml-dsa-65, ml-dsa-87, or slh-dsa-shake-128s"
        )
        raise typer.Exit(2)
    if suri is not None and suri_stdin:
        app_ctx.output.error("--suri and --suri-stdin are mutually exclusive")
        raise typer.Exit(2)
    if suri is not None and not suri.strip():
        app_ctx.output.error("--suri cannot be empty; omit --suri to generate random keys")
        raise typer.Exit(2)
    if suri_stdin:
        line = sys.stdin.readline()
        if line == "":
            app_ctx.output.error("unexpected EOF while reading --suri-stdin")
            raise typer.Exit(1)
        suri = line.rstrip("\r\n")
        if not suri.strip():
            app_ctx.output.error("--suri-stdin cannot be empty")
            raise typer.Exit(1)
        if sys.stdin.read(1):
            app_ctx.output.error("--suri-stdin accepts exactly one line")
            raise typer.Exit(1)
    endpoint = resolve_endpoint(app_ctx.network)[1]
    parsed = urllib.parse.urlsplit(endpoint)
    if parsed.scheme not in ("ws", "wss"):
        app_ctx.output.error("authority-key generation requires a ws:// or wss:// node endpoint")
        raise typer.Exit(1)
    if suri and parsed.scheme == "ws" and not _is_loopback_host(parsed.hostname):
        app_ctx.output.error(
            "refusing to send a secret SURI over an unencrypted non-loopback ws:// endpoint",
            help="use wss:// or a local loopback validator node",
        )
        raise typer.Exit(1)
    if suri and not suri_stdin:
        warn_argv_secrets(app_ctx.output, {"--suri": suri})

    async def generate(client):
        encoded = await client._substrate.raw.rpc_request(
            "author_generatePqConsensusKeys", [suri, key_type, account]
        )
        data = bytes.fromhex(encoded.removeprefix("0x"))
        scheme, public_len, signature_len = schemes[key_type]
        offset = 0
        aura, offset = _decode_pq_authority(data, offset, scheme, public_len)
        grandpa, offset = _decode_pq_authority(data, offset, scheme, public_len)
        proofs = []
        for _ in range(2):
            length, offset = _compact_uint(data, offset)
            if length != signature_len or offset + length > len(data):
                raise ValueError("node returned an invalid proof length")
            proofs.append(data[offset : offset + length])
            offset += length
        if offset != len(data):
            raise ValueError("node returned trailing authority-key data")
        return aura, grandpa, proofs

    def _decode_pq_authority(
        data: bytes, offset: int, expected_scheme: int, expected_public_len: int
    ) -> tuple[bytes, int]:
        start = offset
        if offset + 2 >= len(data):
            raise ValueError("node returned a malformed authority-key response")
        # Canonical derived enum SCALE for PqAuthorityId::Pq { scheme, public }:
        # 0x01 || scheme_u8 || Compact<u32>(public_len) || public_bytes.
        if data[offset] != 0x01 or data[offset + 1] != expected_scheme:
            raise ValueError("node returned an unexpected authority scheme")
        pub_len, offset = _compact_uint(data, offset + 2)
        if pub_len != expected_public_len or offset + pub_len > len(data):
            raise ValueError("node returned an invalid authority public key length")
        offset += pub_len
        return data[start:offset], offset

    def _compact_uint(data: bytes, offset: int) -> tuple[int, int]:
        if offset >= len(data):
            raise ValueError("node returned a malformed authority-key response")
        mode = data[offset] & 3
        if mode == 0:
            return data[offset] >> 2, offset + 1
        if mode == 1:
            if offset + 2 > len(data):
                raise ValueError("node returned a malformed authority-key response")
            return int.from_bytes(data[offset : offset + 2], "little") >> 2, offset + 2
        if mode == 2:
            if offset + 4 > len(data):
                raise ValueError("node returned a malformed authority-key response")
            return int.from_bytes(data[offset : offset + 4], "little") >> 2, offset + 4
        raise ValueError("non-canonical compact authority response")

    # Never rotate keystore-mutating RPCs onto fallback endpoints or retry indefinitely.
    has_endpoint_attrs = hasattr(app_ctx, "fallback_endpoints")
    prev_fallbacks = getattr(app_ctx, "fallback_endpoints", None)
    prev_archives = getattr(app_ctx, "archive_endpoints", None)
    prev_retry = getattr(app_ctx, "retry_forever", False)
    if has_endpoint_attrs:
        app_ctx.fallback_endpoints = "none"
        app_ctx.archive_endpoints = "none"
        app_ctx.retry_forever = False
    try:
        aura, grandpa, (aura_pop, grandpa_pop) = app_ctx.run(generate)
    except (ValueError, OSError) as error:
        app_ctx.output.error(f"could not generate authority keys: {error}")
        raise typer.Exit(1)
    finally:
        if has_endpoint_attrs:
            app_ctx.fallback_endpoints = prev_fallbacks
            app_ctx.archive_endpoints = prev_archives
            app_ctx.retry_forever = prev_retry
    fields = {
        "account": account,
        "type": key_type,
        "aura": "0x" + aura.hex(),
        "grandpa": "0x" + grandpa.hex(),
        "aura_proof_of_possession": "0x" + aura_pop.hex(),
        "grandpa_proof_of_possession": "0x" + grandpa_pop.hex(),
    }
    app_ctx.output.detail("PQ authority keys", fields)
    if not app_ctx.output.json_mode:
        app_ctx.output.alert(
            "Register and activate these keys through the reviewed sudo rotation flow."
        )


@app.command("migrate", rich_help_panel=PANEL_SECURITY)
@with_tx_globals
def migrate_wallet(
    ctx: typer.Context,
    pq_wallet_name: Optional[str] = typer.Option(
        None, "--pq-wallet-name", "--pq-wallet.name", help="Name for the new PQ or migrated wallet."
    ),
    migration_type: Optional[str] = typer.Option(
        None,
        "--type",
        help=(
            "Default (implies --zk unless --ledger): hashed-sr25519, or hashed-ed25519. "
            "--zk / --ledger migration also accepts ml-dsa-65 or p384-rolling. "
            "Pre-freeze EC bind: ml-dsa-65, p384-rolling, slh-dsa-shake-128s, or ml-dsa-44."
        ),
    ),
    seed_stdin: bool = typer.Option(
        False, "--seed-stdin", help="Read the 32-byte hex mini secret from stdin."
    ),
    generate_pq: bool = typer.Option(
        False,
        "--generate-pq",
        help="Generate an independent PQ key; permits EC-signing derived-key wallets.",
    ),
    zk: bool = typer.Option(False, "--zk", help="Use the unsigned RISC Zero migration proof."),
    ledger: bool = typer.Option(
        False, "--ledger", help="Derive from a Ledger BIP32-Ed25519 recovery phrase."
    ),
    address: Optional[str] = typer.Option(
        None,
        "--address",
        help="Expected SS58 address (required with --ledger, or with --zk mnemonic/SURI proving).",
    ),
    derivation_path: str = typer.Option(
        "m/44'/354'/0'/0'/0'",
        "--derivation-path",
        help=(
            "Ledger BIP32 path (max depth 8) or Substrate SURI path (e.g. //Alice/soft) with --zk."
        ),
    ),
    mnemonic_stdin: bool = typer.Option(
        False,
        "--mnemonic-stdin",
        help="Read exactly one phrase line from stdin; never put a phrase in argv/env.",
    ),
    passphrase_stdin: bool = typer.Option(
        False,
        "--passphrase-stdin",
        help=(
            "Read an optional BIP39 passphrase / SURI password from the next stdin line "
            "(with --mnemonic-stdin)."
        ),
    ),
    recovery_slh_public: Optional[str] = typer.Option(
        None,
        "--recover-slh-public",
        help="Recover an existing SLH key by its 32-byte public key, including offline with --zk.",
    ),
    classical_scheme: str = typer.Option(
        "sr25519",
        "--classical-scheme",
        help="Classical key scheme for --zk mnemonic/SURI proving: sr25519 or ed25519.",
    ),
    hotkey: bool = typer.Option(
        False,
        "--hotkey",
        help="Migrate the wallet hotkey instead of the coldkey.",
    ),
    genesis_hash: Optional[str] = typer.Option(
        None,
        "--genesis-hash",
        help="32-byte 0x-hex chain genesis hash for offline proving (with --proof-out).",
    ),
    proof_out: Optional[Path] = typer.Option(
        None,
        "--proof-out",
        help=(
            "Generate the local proof and PQ wallet completely offline and "
            "write the proof JSON here."
        ),
    ),
    proof_in: Optional[Path] = typer.Option(
        None,
        "--proof-in",
        help=(
            "Submit a previously generated offline proof JSON from an online "
            "machine without secrets."
        ),
    ),
    overwrite: bool = typer.Option(False, "--overwrite", help="Replace an existing PQ wallet."),
):
    """Bind a deterministic PQ key to this sr25519 or ed25519 coldkey or hotkey."""
    from types import SimpleNamespace

    from ... import pq_migration as pq
    from ...keyfiles import resolve_key_password
    from ...seed_migration import (
        match_existing_binding,
        migrate_seed,
        reject_unsupported_tx_options,
        submit_proof_package,
    )

    app_ctx: AppContext = ctx_of(ctx)
    if not isinstance(passphrase_stdin, bool):
        passphrase_stdin = bool(passphrase_stdin.default)
    if isinstance(classical_scheme, typer.models.OptionInfo):
        classical_scheme = str(classical_scheme.default)
    if not isinstance(hotkey, bool):
        hotkey = bool(hotkey.default)
    if isinstance(genesis_hash, typer.models.OptionInfo):
        genesis_hash = genesis_hash.default
    if isinstance(proof_out, typer.models.OptionInfo):
        proof_out = proof_out.default
    if isinstance(proof_in, typer.models.OptionInfo):
        proof_in = proof_in.default
    if isinstance(migration_type, typer.models.OptionInfo):
        migration_type = migration_type.default
    if isinstance(recovery_slh_public, typer.models.OptionInfo):
        recovery_slh_public = recovery_slh_public.default
    expected_slh = None
    if recovery_slh_public is not None:
        if (
            not zk
            or ledger
            or proof_in is not None
            or migration_type != "slh-dsa-shake-128s"
            or derivation_path not in ("", "m/44'/354'/0'/0'/0'")
        ):
            app_ctx.output.error(
                "--recover-slh-public requires base --zk --type slh-dsa-shake-128s"
            )
            raise typer.Exit(2)
        try:
            expected_slh = pq.public_bytes(recovery_slh_public)
            if len(expected_slh) != 32:
                raise ValueError()
        except ValueError:
            app_ctx.output.error("--recover-slh-public requires 32 hex bytes")
            raise typer.Exit(2)
    role = "hotkey" if hotkey else "coldkey"
    allow_external_signer = bool(generate_pq and not zk and not ledger and proof_in is None)
    reject_unsupported_tx_options(
        app_ctx, "wallet migrate", allow_external_signer=allow_external_signer
    )
    if proof_in is not None:
        if (
            proof_out is not None
            or genesis_hash is not None
            or generate_pq
            or mnemonic_stdin
            or passphrase_stdin
            or seed_stdin
        ):
            app_ctx.output.error(
                "--proof-in cannot be combined with --proof-out, --genesis-hash, --generate-pq, "
                "--mnemonic-stdin, --passphrase-stdin, or --seed-stdin"
            )
            raise typer.Exit(2)
        if ledger and zk:
            app_ctx.output.error("--ledger and --zk are mutually exclusive")
            raise typer.Exit(2)
        expected_kind = "ledger" if ledger else ("mini-secret" if zk else None)
        submit_proof_package(app_ctx, proof_path=proof_in, expected_kind=expected_kind)
        return
    if not (zk or ledger or generate_pq) and (
        migration_type is None or migration_type.lower().startswith("hashed-")
    ):
        # Default `wallet migrate` is the in-place hashed rotating wallet migration.
        zk = True
    if (proof_out is not None or genesis_hash is not None) and not (ledger or zk):
        app_ctx.output.error("--proof-out and --genesis-hash require --ledger or --zk")
        raise typer.Exit(2)
    if pq_wallet_name is None:
        app_ctx.output.error("--pq-wallet-name is required")
        raise typer.Exit(2)
    if generate_pq and (zk or ledger or seed_stdin or passphrase_stdin):
        app_ctx.output.error(
            "--generate-pq cannot be combined with --zk, --ledger, --seed-stdin, "
            "or --passphrase-stdin"
        )
        raise typer.Exit(2)
    if zk or ledger:
        raw_type = migration_type or "hashed-sr25519"
        if raw_type in ("ml-dsa-65", "p384-rolling") or expected_slh is not None:
            migration_type = raw_type
        else:
            try:
                migration_type = pq.normalize_rotating_scheme(raw_type)
            except ValueError as error:
                app_ctx.output.error(
                    f"{error} (or use ml-dsa-65 / p384-rolling for commitment migration)"
                )
                raise typer.Exit(2)
    else:
        migration_type = pq.normalize_scheme(migration_type or "ml-dsa-65")
        if migration_type not in pq.PQ_SCHEMES:
            app_ctx.output.error(
                "--type must be ml-dsa-65, p384-rolling, slh-dsa-shake-128s, or ml-dsa-44"
            )
            raise typer.Exit(2)
    if generate_pq and migration_type == "p384-rolling":
        app_ctx.output.error("--generate-pq is not supported with --type p384-rolling")
        raise typer.Exit(2)
    if ledger and zk:
        app_ctx.output.error("--ledger and --zk are mutually exclusive")
        raise typer.Exit(2)
    if ledger and hotkey:
        app_ctx.output.error("--hotkey cannot be combined with --ledger")
        raise typer.Exit(2)
    if passphrase_stdin and not (ledger or zk):
        app_ctx.output.error("--passphrase-stdin is only used with --ledger or --zk")
        raise typer.Exit(2)
    if passphrase_stdin and not mnemonic_stdin:
        app_ctx.output.error("--passphrase-stdin requires --mnemonic-stdin")
        raise typer.Exit(2)
    if ledger:
        if seed_stdin:
            app_ctx.output.error("--seed-stdin is only used with --zk")
            raise typer.Exit(2)
        if address is None:
            app_ctx.output.error("--address is required with --ledger")
            raise typer.Exit(2)
        migrate_seed(
            app_ctx,
            kind="ledger",
            address=address,
            derivation_path=derivation_path,
            pq_wallet_name=pq_wallet_name,
            mnemonic_stdin=mnemonic_stdin,
            passphrase_stdin=passphrase_stdin,
            migration_type=migration_type,
            unlock_options=_unlock_options(app_ctx),
            overwrite=overwrite,
            genesis_hash=genesis_hash,
            proof_out=proof_out,
        )
        return
    if zk:
        suri_path = "" if derivation_path == "m/44'/354'/0'/0'/0'" else derivation_path
        zk_mnemonic_mode = bool(
            mnemonic_stdin or passphrase_stdin or suri_path or address is not None
        )
        if zk_mnemonic_mode:
            if seed_stdin:
                app_ctx.output.error("--seed-stdin cannot be combined with mnemonic/SURI proving")
                raise typer.Exit(2)
            if address is None:
                app_ctx.output.error(
                    "--address is required with --zk mnemonic/SURI proving "
                    "(or omit --mnemonic-stdin / --derivation-path to migrate a local wallet)"
                )
                raise typer.Exit(2)
            migrate_seed(
                app_ctx,
                kind="mini-secret",
                address=address,
                derivation_path=suri_path,
                pq_wallet_name=pq_wallet_name,
                mnemonic_stdin=mnemonic_stdin,
                passphrase_stdin=passphrase_stdin,
                migration_type=migration_type,
                unlock_options=_unlock_options(app_ctx),
                overwrite=overwrite,
                genesis_hash=genesis_hash,
                proof_out=proof_out,
                role=role,
                use_mnemonic=True,
                classical_scheme_name=classical_scheme,
                recovery_slh_public=expected_slh,
            )
            return
        try:
            if hotkey:
                confirm_wallet(
                    app_ctx,
                    help_text="Existing wallet whose hotkey to migrate.",
                    require_coldkey=False,
                    hotkey_help="Existing sr25519 or ed25519 hotkey to migrate.",
                )
            else:
                confirm_wallet(app_ctx, help_text="Existing sr25519 or ed25519 wallet to migrate.")
            source = app_ctx.wallet()
            address = pq._role_pub(source, role).ss58_address
        except OSError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(1)
        migrate_seed(
            app_ctx,
            kind="mini-secret",
            address=address,
            derivation_path="",
            pq_wallet_name=pq_wallet_name,
            mnemonic_stdin=False,
            seed_stdin=seed_stdin,
            migration_type=migration_type,
            unlock_options=_unlock_options(app_ctx),
            overwrite=overwrite,
            genesis_hash=genesis_hash,
            proof_out=proof_out,
            role=role,
            recovery_slh_public=expected_slh,
        )
        return
    uses_external = (
        callable(getattr(app_ctx, "uses_external_signer", None)) and app_ctx.uses_external_signer()
    )
    external_signer = None
    source = None
    if uses_external:
        ext_addr = (
            app_ctx.external_signer_address()
            if callable(getattr(app_ctx, "external_signer_address", None))
            else None
        )
        if not (getattr(app_ctx, "dry_run", False) and ext_addr):
            external_signer = app_ctx.run(lambda _c: app_ctx.resolve_signing_wallet(role))
            ext_addr = external_signer.ss58_address
        pub_kp = wallets.Keypair(ss58_address=ext_addr)
        source = SimpleNamespace(coldkeypub=pub_kp, hotkeypub=pub_kp)
        address = ext_addr
    else:
        if hotkey:
            confirm_wallet(
                app_ctx,
                help_text="Existing wallet whose hotkey to migrate.",
                require_coldkey=False,
                hotkey_help="Existing sr25519 or ed25519 hotkey to migrate.",
            )
        else:
            confirm_wallet(app_ctx, help_text="Existing sr25519 or ed25519 wallet to migrate.")
        source = app_ctx.wallet()
    destination = (
        wallets.open_wallet(
            name=pq_wallet_name, hotkey=app_ctx.hotkey_name, path=app_ctx.wallet_path
        )
        if hotkey
        else wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    )
    if not uses_external:
        try:
            if role == "coldkey":
                pq.check_distinct_wallet_paths(source, destination)
            else:
                pq.check_distinct_wallet_paths(source, destination, role=role)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
    dest_secret_file, dest_pub_file = pq._role_files(destination, role)
    dest_exists = Path(dest_secret_file.path).exists() or Path(dest_pub_file.path).exists()
    if generate_pq and dest_exists:
        app_ctx.output.error(
            "refusing to overwrite an existing PQ wallet with --generate-pq",
            note=(
                "generating a fresh independent key would destroy any previously saved "
                "candidate key if an earlier bind transaction lands on-chain"
            ),
            help="check `btcli wallet pq-status` first, or choose a distinct --pq-wallet-name",
        )
        raise typer.Exit(2)
    if not overwrite and dest_exists:
        app_ctx.output.error("the PQ wallet already exists; choose a new wallet name")
        raise typer.Exit(1)

    if not uses_external:
        try:
            address = pq._role_pub(source, role).ss58_address
        except (KeyfileError, ValueError, OSError) as error:
            _report_unlock_error(app_ctx, error)

    def _freeze_help() -> str:
        if migration_type == "p384-rolling":
            return (
                "P-384 rolling keys are frozen while EcFrozen is active; rerun with --zk "
                "(local wallet or --mnemonic-stdin) or --ledger using --type hashed-sr25519, "
                "--type hashed-ed25519, or --type ml-dsa-65 (slh-dsa-shake-128s is supported "
                "for pre-freeze direct binding and root governance recovery via "
                "`btcli wallet recover-pq`)"
            )
        if generate_pq:
            return (
                "proof migration (--zk / --ledger) requires proving knowledge of the original "
                "seed, mnemonic, or mini secret and cannot be combined with --generate-pq; "
                "rerun without --generate-pq using --zk or --ledger (hashed-sr25519, "
                "hashed-ed25519, or ml-dsa-65). Accounts without recoverable seed/mnemonic "
                "material require root governance recovery (`btcli wallet recover-pq`, which "
                "supports ml-dsa-65 and slh-dsa-shake-128s)"
            )
        return (
            "rerun with --zk (local sr25519/ed25519 wallet or --mnemonic-stdin with "
            "optional --derivation-path) or --ledger using --type hashed-sr25519, "
            "--type hashed-ed25519, or --type ml-dsa-65; if the original seed is lost, "
            "request root governance recovery (`btcli wallet recover-pq`, which supports "
            "ml-dsa-65 and slh-dsa-shake-128s)"
        )

    async def check(client):
        substrate = client._substrate.raw
        finalized = (
            await substrate.get_chain_finalised_head()
            if hasattr(substrate, "get_chain_finalised_head")
            else None
        )
        if finalized is not None:
            bound, _committed, frozen = await asyncio.gather(
                substrate.query("PqKeys", "PqKeyOf", [address], block_hash=finalized),
                substrate.query("PqKeys", "PqCommitmentOf", [address], block_hash=finalized),
                substrate.query("PqKeys", "EcFrozen", block_hash=finalized),
            )
            if bound is None and _committed is None:
                best_bound, best_committed = await asyncio.gather(
                    substrate.query("PqKeys", "PqKeyOf", [address]),
                    substrate.query("PqKeys", "PqCommitmentOf", [address]),
                )
                if best_bound is not None or best_committed is not None:
                    raise ValueError(
                        "an unfinalized PQ binding is present in the best block; "
                        "wait for finalization before retrying"
                    )
        else:
            bound, _committed, frozen = await asyncio.gather(
                substrate.query("PqKeys", "PqKeyOf", [address]),
                substrate.query("PqKeys", "PqCommitmentOf", [address]),
                substrate.query("PqKeys", "EcFrozen"),
            )
        genesis = (
            await substrate.genesis_hash()
            if migration_type in ("slh-dsa-shake-128s", "ml-dsa-44")
            else None
        )
        confirmed_nonce = None
        next_index = None
        if generate_pq and not getattr(app_ctx, "dry_run", False):
            account, next_index = await asyncio.gather(
                substrate.query("System", "Account", [address]),
                substrate.get_account_next_index(address, use_cache=False),
            )
            confirmed_nonce = int((account or {}).get("nonce", 0))
        return genesis, bound, _committed, frozen, confirmed_nonce, next_index

    try:
        genesis, bound, committed, frozen, confirmed_nonce, next_index = app_ctx.run(check)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    if getattr(app_ctx, "dry_run", False):
        app_ctx.output.detail(
            "PQ migration preview",
            {
                "dry_run": True,
                "address": address,
                "scheme": migration_type,
                "pq_wallet": pq_wallet_name,
                "generate_pq": generate_pq,
                "already_bound": bound is not None or committed is not None,
                "ec_frozen": bool(frozen),
            },
        )
        return

    if frozen and bound is None and committed is None:
        app_ctx.output.error(
            "EC binding is frozen; EC-signed migration is unavailable",
            help=_freeze_help(),
        )
        raise typer.Exit(1)

    save_role_kwargs = {"role": role} if role != "coldkey" else {}
    try:
        if uses_external:
            if external_signer is None:
                external_signer = app_ctx.run(lambda _c: app_ctx.resolve_signing_wallet(role))
            signing_kp = external_signer
            key = None
            rolling = None
        else:
            source_password = wallets.resolve_wallet_password(
                source, role=role, **_unlock_options(app_ctx)
            )
            signing_kp = (
                source.get_hotkey(source_password)
                if hotkey
                else source.get_coldkey(source_password)
            )
            if generate_pq:
                if signing_kp.crypto_type not in (wallets.CRYPTO_SR25519, wallets.CRYPTO_ED25519):
                    raise ValueError(
                        f"generated-key migration requires an sr25519 or ed25519 {role}"
                    )
                key = None
                rolling = None
            else:
                secret = pq.mini_secret(
                    source, signing_kp, seed_stdin=seed_stdin, role=role, password=source_password
                )
                expected_slh = None
                if (
                    migration_type == "slh-dsa-shake-128s"
                    and isinstance(bound, dict)
                    and bound.get("scheme") in ("SlhDsaShake128s", "slhDsaShake128s")
                ):
                    expected_slh = pq.public_bytes(bound["public"])
                key = pq.substrate_base_migration_key(secret, migration_type, expected_slh)
                rolling = key.p384_rolling_keypair(0) if migration_type == "p384-rolling" else None
    except (KeyfileError, ValueError, OSError) as error:
        _report_unlock_error(app_ctx, error)

    if bound is not None or committed is not None:
        if generate_pq or key is None:
            app_ctx.output.error(
                "on-chain PQ key or commitment already exists for this address",
                help="run `btcli wallet pq-status` to inspect the existing binding",
            )
            raise typer.Exit(1)
        binding_key = rolling if rolling is not None else key
        if migration_type in ("slh-dsa-shake-128s", "ml-dsa-44"):
            expected_algorithm = pq.runtime_pq_scheme(migration_type)
            expected_hash = b""
        elif rolling is not None:
            expected_algorithm = "P384Rolling"
            expected_hash = bytes(rolling.commitment)
        else:
            expected_algorithm = "MlDsa65"
            expected_hash = bytes.fromhex(pq.commitment(bytes(key.public_key)).removeprefix("0x"))
        matched, recovered_index = match_existing_binding(
            bound,
            committed,
            key=key,
            migration_type=migration_type,
            public_key=bytes(binding_key.public_key),
            commitment_hash=expected_hash,
            algorithm=expected_algorithm,
        )
        if not matched:
            app_ctx.output.error("on-chain PQ key or commitment does not match the derived key")
            raise typer.Exit(1)
        wallet_saved = False
        if not dest_exists or overwrite:
            password = wallets.resolve_wallet_password(
                destination, role=role, **_unlock_options(app_ctx)
            )
            if password is None:
                password = resolve_key_password(
                    prompt="Enter new PQ wallet password: ", confirm=True
                )
            if password is None:
                app_ctx.output.error("a password is required for the encrypted PQ wallet")
                raise typer.Exit(1)
            pq.save_wallet(
                key,
                source,
                destination,
                password,
                pq_key_type=migration_type,
                overwrite=overwrite,
                **save_role_kwargs,
            )
            wallet_saved = True
        done_fields: dict[str, Any] = {
            "address": address,
            "scheme": migration_type,
            "pq_wallet": pq_wallet_name,
            "already_bound": True,
            "wallet_saved": wallet_saved,
        }
        if role != "coldkey":
            done_fields["role"] = role
        if recovered_index is not None:
            done_fields["rolling_index"] = recovered_index
        app_ctx.output.detail("PQ migration already complete", done_fields)
        return

    if frozen:
        app_ctx.output.error(
            "EC binding is frozen; EC-signed migration is unavailable",
            help=_freeze_help(),
        )
        raise typer.Exit(1)

    if generate_pq:
        if confirmed_nonce is not None and next_index is not None and next_index > confirmed_nonce:
            app_ctx.output.error(
                f"account {address} has a pending transaction in the pool "
                f"(pending nonce {next_index} > confirmed nonce {confirmed_nonce})",
                note=(
                    "generating a new independent PQ key while a previous bind may still be "
                    "pending risks permanently losing access"
                ),
                help="wait for pending transactions to finalize and check `btcli wallet pq-status`",
            )
            raise typer.Exit(1)
        key = pq.keypair_class(migration_type).generate()

    assert key is not None
    binding_key = rolling if rolling is not None else key
    binding_commitment = (
        {"alg": "P384Rolling", "hash": bytes(rolling.commitment)}
        if rolling is not None
        else {
            "alg": "MlDsa65",
            "hash": bytes.fromhex(pq.commitment(bytes(key.public_key)).removeprefix("0x")),
        }
    )
    fields = {
        "address": address,
        "scheme": migration_type,
        "pq_fingerprint": pq.fingerprint(bytes(binding_key.public_key)),
        "pq_wallet": pq_wallet_name,
    }
    if role != "coldkey":
        fields["role"] = role
    if generate_pq:
        warning = (
            "Back up the independently generated PQ secret before binding. Once binding succeeds, "
            "the original seed or mnemonic cannot recover it, even before an EC freeze; losing "
            "this secret and its backups requires root governance recovery "
            "(`btcli wallet recover-pq`)."
        )
        if app_ctx.output.json_mode:
            fields["warning"] = warning
    app_ctx.output.detail("PQ migration binding", fields)
    if generate_pq and not app_ctx.output.json_mode:
        app_ctx.output.alert(warning)
    app_ctx.confirm(f"Bind this PQ key to {address}?")
    password = wallets.resolve_wallet_password(destination, role=role, **_unlock_options(app_ctx))
    if password is None:
        password = resolve_key_password(prompt="Enter new PQ wallet password: ", confirm=True)
    if password is None:
        app_ctx.output.error("a password is required for the encrypted PQ wallet")
        raise typer.Exit(1)
    direct_ec_bind = migration_type in ("slh-dsa-shake-128s", "ml-dsa-44")
    binding_call = (
        calls.PqKeys.bind_with_ec_signature(
            scheme=pq.runtime_pq_scheme(migration_type),
            pq_public=bytes(key.public_key),
            pq_signature=key.sign_ec_binding(
                bytes.fromhex(genesis.removeprefix("0x")), pq.ss58_decode(address)
            ),
        )
        if direct_ec_bind
        else calls.PqKeys.bind_with_commitment(commitment=binding_commitment)
    )
    pq.save_wallet(
        key,
        source,
        destination,
        password,
        pq_key_type=migration_type,
        overwrite=overwrite,
        **save_role_kwargs,
    )
    try:

        async def bind(client):
            result = await client.submit_call(
                binding_call,
                signing_kp,
                shielded=False,
                wait_for_inclusion=True,
                wait_for_finalization=True,
            )
            result.raise_for_failure()
            if direct_ec_bind:
                stored = await client.query(
                    storage.PqKeys.PqKeyOf, [address], block_hash=result.block_hash
                )
                if not isinstance(stored, dict) or pq.public_bytes(stored["public"]) != bytes(
                    key.public_key
                ):
                    raise ValueError("on-chain PQ binding did not match the local public key")
            else:
                stored = await client.query(
                    storage.PqKeys.PqCommitmentOf, [address], block_hash=result.block_hash
                )
                if not isinstance(stored, dict) or pq.public_bytes(stored["hash"]) != bytes(
                    binding_commitment["hash"]
                ):
                    raise ValueError("on-chain commitment did not match the local public key")
            return result

        result = app_ctx.run(bind)
    except (ValueError, OSError) as error:
        app_ctx.output.error(
            f"PQ binding failed: {error}",
            note="the local PQ wallet was saved; check pq-status before retrying",
        )
        raise typer.Exit(1)
    app_ctx.output.detail(
        "PQ migration complete", {**fields, "bound": True, "block_hash": result.block_hash}
    )


@app.command("set-ec-frozen", rich_help_panel=PANEL_SECURITY)
@with_tx_globals
def set_ec_frozen(
    ctx: typer.Context,
    frozen: str = typer.Option(..., "--frozen", help="EC freeze state: true or false."),
):
    """Set EC freeze through sudo, using this wallet's EC or bound PQ signature."""
    from ...seed_migration import reject_unsupported_tx_options
    from ...signing import resolve_signer

    app_ctx: AppContext = ctx_of(ctx)
    reject_unsupported_tx_options(app_ctx, "wallet set-ec-frozen")
    if frozen not in ("true", "false"):
        app_ctx.output.error("--frozen must be true or false")
        raise typer.Exit(2)
    frozen = frozen == "true"
    confirm_wallet(app_ctx, help_text="Sudo wallet to sign the EC freeze change.")
    wallet = app_ctx.wallet()
    address = wallet.coldkeypub.ss58_address

    async def check_sudo(client):
        return await client.query(storage.Sudo.Key)

    if app_ctx.run(check_sudo) != address:
        app_ctx.output.error("this wallet is not the on-chain sudo key")
        raise typer.Exit(1)
    if getattr(app_ctx, "dry_run", False):
        app_ctx.output.detail(
            "EC freeze preview", {"dry_run": True, "address": address, "ec_frozen": frozen}
        )
        return
    app_ctx.output.detail("EC freeze change", {"address": address, "ec_frozen": frozen})
    app_ctx.confirm(f"Set EC frozen to {str(frozen).lower()} through sudo?")
    try:

        async def submit(client):
            inner = await client.compose(calls.PqKeys.set_ec_frozen(frozen=frozen))
            result = await client.submit_call(
                calls.Sudo.sudo(call=inner),
                resolve_signer(
                    wallet,
                    password=wallets.resolve_wallet_password(wallet, **_unlock_options(app_ctx)),
                ),
                shielded=False,
                wait_for_inclusion=True,
                wait_for_finalization=True,
            )
            result.raise_for_failure()
            current = bool(
                await client.query(storage.PqKeys.EcFrozen, block_hash=result.block_hash)
            )
            if current != frozen:
                raise ValueError("on-chain EC freeze state did not match the requested value")
            return result

        result = app_ctx.run(submit)
    except (ValueError, OSError) as error:
        app_ctx.output.error(f"EC freeze change failed: {error}")
        raise typer.Exit(1)
    app_ctx.output.detail(
        "EC freeze updated",
        {"address": address, "ec_frozen": frozen, "block_hash": result.block_hash},
    )


@app.command("bind-sudo-pq", rich_help_panel=PANEL_SECURITY)
@with_tx_globals
def bind_sudo_pq(
    ctx: typer.Context,
    pq_wallet_name: str = typer.Option(
        ...,
        "--pq-wallet-name",
        "--pq-wallet.name",
        help="Name for the new encrypted Sudo PQ wallet.",
    ),
    migration_type: str = typer.Option(
        "ml-dsa-44",
        "--type",
        help="Sudo PQ scheme: ml-dsa-44 (default), ml-dsa-65, or slh-dsa-shake-128s.",
    ),
    generate_pq: bool = typer.Option(
        True,
        "--generate-pq/--deterministic",
        help=(
            "Generate an independent PQ key (default) or derive deterministically from "
            "the Sudo mini-secret."
        ),
    ),
    overwrite: bool = typer.Option(False, "--overwrite", help="Replace an existing PQ wallet."),
    use_existing: bool = typer.Option(
        False,
        "--use-existing",
        help=(
            "Bind the PQ key already stored in --pq-wallet-name (for example one made with "
            "`wallet new-pq` or `wallet regen-pq`) instead of creating a new key. The scheme "
            "is read from that wallet and --type is ignored."
        ),
    ),
):
    """Bind a PQ key (ML-DSA-44, ML-DSA-65, or SLH-DSA) to the on-chain Sudo key via root."""
    from ... import pq_migration as pq
    from ...keyfiles import resolve_key_password
    from ...seed_migration import reject_unsupported_tx_options
    from ...signing import resolve_signer

    app_ctx: AppContext = ctx_of(ctx)
    if isinstance(migration_type, typer.models.OptionInfo):
        migration_type = str(migration_type.default)
    if not isinstance(generate_pq, bool):
        generate_pq = bool(generate_pq.default)
    if not isinstance(overwrite, bool):
        overwrite = bool(overwrite.default)
    if not isinstance(use_existing, bool):
        use_existing = bool(use_existing.default)
    reject_unsupported_tx_options(app_ctx, "wallet bind-sudo-pq")
    if use_existing and overwrite:
        app_ctx.output.error("--use-existing cannot be combined with --overwrite")
        raise typer.Exit(2)
    if use_existing:
        generate_pq = False
    cli_scheme = pq.normalize_scheme(migration_type)
    if cli_scheme not in pq.SUDO_PQ_SCHEMES:
        app_ctx.output.error("--type must be ml-dsa-44, ml-dsa-65, or slh-dsa-shake-128s")
        raise typer.Exit(2)
    runtime_scheme = pq.runtime_pq_scheme(cli_scheme)

    confirm_wallet(app_ctx, help_text="Sudo wallet to bind a PQ key for.")
    sudo_wallet = app_ctx.wallet()
    sudo_address = sudo_wallet.coldkeypub.ss58_address
    destination = wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    try:
        pq.check_distinct_wallet_paths(sudo_wallet, destination)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(2)
    dest_secret, dest_pub = pq._role_files(destination, "coldkey")
    dest_exists = Path(dest_secret.path).exists() or Path(dest_pub.path).exists()
    if use_existing:
        existing_scheme = pq.wallet_scheme(destination)
        if not Path(dest_secret.path).exists() or existing_scheme not in pq.SUDO_PQ_SCHEMES:
            app_ctx.output.error(
                f"PQ wallet {pq_wallet_name!r} not found or not an ml-dsa-44, ml-dsa-65, "
                "or slh-dsa-shake-128s wallet"
            )
            raise typer.Exit(1)
        if destination.coldkeypub.ss58_address != sudo_address:
            app_ctx.output.error(f"PQ wallet {pq_wallet_name!r} is not linked to the Sudo account")
            raise typer.Exit(1)
        cli_scheme = existing_scheme
        runtime_scheme = pq.runtime_pq_scheme(cli_scheme)
    elif generate_pq and dest_exists:
        app_ctx.output.error("refusing to overwrite an existing PQ wallet with --generate-pq")
        raise typer.Exit(2)
    elif not overwrite and dest_exists:
        app_ctx.output.error("the PQ wallet already exists; choose a new wallet name")
        raise typer.Exit(1)

    async def inspect_sudo(client):
        sudo_key = await client.query(storage.Sudo.Key)
        genesis = await client._substrate.raw.genesis_hash()
        return sudo_key, genesis

    sudo_key, genesis = app_ctx.run(inspect_sudo)
    if sudo_key != sudo_address:
        app_ctx.output.error("this wallet is not the on-chain sudo key")
        raise typer.Exit(1)

    if getattr(app_ctx, "dry_run", False):
        app_ctx.output.detail(
            "Sudo PQ key binding preview",
            {
                "dry_run": True,
                "sudo": sudo_address,
                "scheme": cli_scheme,
                "pq_wallet": pq_wallet_name,
            },
        )
        return

    if use_existing:
        existing_password = wallets.resolve_wallet_password(
            destination, **_unlock_options(app_ctx)
        )
        if existing_password is None:
            existing_password = resolve_key_password(prompt="Enter PQ wallet password: ")
        if existing_password is None:
            app_ctx.output.error("a password is required to unlock the PQ wallet")
            raise typer.Exit(1)
        try:
            key = pq.load_wallet_key(destination, existing_password)
        except (ValueError, KeyfileError) as error:
            _report_unlock_error(app_ctx, error)
    elif generate_pq:
        key = pq.keypair_class(cli_scheme).generate()
    else:
        sudo_password = wallets.resolve_wallet_password(sudo_wallet, **_unlock_options(app_ctx))
        sudo_kp = sudo_wallet.get_coldkey(sudo_password)
        secret = pq.mini_secret(sudo_wallet, sudo_kp, password=sudo_password)
        key = pq.keypair_class(cli_scheme).from_mini_secret(secret)

    pub_bytes = bytes(key.public_key)
    fields = {
        "sudo": sudo_address,
        "scheme": cli_scheme,
        "pq_fingerprint": pq.fingerprint(pub_bytes),
        "pq_wallet": pq_wallet_name,
    }
    app_ctx.output.detail("Sudo PQ key binding", fields)
    app_ctx.confirm(f"Bind {cli_scheme} PQ key to Sudo account {sudo_address} through sudo?")
    password = existing_password if use_existing else None
    if not use_existing:
        password = wallets.resolve_wallet_password(destination, **_unlock_options(app_ctx))
    if password is None:
        password = resolve_key_password(prompt="Enter new PQ wallet password: ", confirm=True)
    if password is None:
        app_ctx.output.error("a password is required for the encrypted PQ wallet")
        raise typer.Exit(1)
    # Preserve the encrypted candidate across a timeout or crash. An existing
    # destination can still be the only key able to sign the outer Sudo call.
    pq_sig = key.sign_ec_binding(
        bytes.fromhex(genesis.removeprefix("0x")), pq.ss58_decode(sudo_address)
    )
    candidate = destination
    candidate_dir = None
    if dest_exists and not use_existing:
        import tempfile

        wallet_root = Path(dest_secret.path).parent.parent
        candidate_dir = Path(
            tempfile.mkdtemp(
                prefix=f"{Path(dest_secret.path).parent.name}-pending-", dir=wallet_root
            )
        )
        candidate = wallets.open_wallet(name=candidate_dir.name, path=str(wallet_root))
    if not use_existing:
        pq.save_wallet(
            key, sudo_wallet, candidate, password, pq_key_type=cli_scheme, overwrite=False
        )
    try:

        async def submit(client):
            inner = await client.compose(
                calls.PqKeys.bind_sudo_pq_key(
                    scheme=runtime_scheme,
                    pq_public=pub_bytes,
                    pq_signature=pq_sig,
                )
            )
            result = await client.submit_call(
                calls.Sudo.sudo(call=inner),
                resolve_signer(
                    sudo_wallet,
                    password=wallets.resolve_wallet_password(
                        sudo_wallet, **_unlock_options(app_ctx)
                    ),
                ),
                shielded=False,
                wait_for_inclusion=True,
                wait_for_finalization=True,
            )
            result.raise_for_failure()
            if not result.block_hash:
                raise ValueError("Sudo binding receipt is missing its finalized block hash")
            stored = await client.query(
                storage.PqKeys.PqKeyOf, [sudo_address], block_hash=result.block_hash
            )
            if (
                not isinstance(stored, dict)
                or pq.normalize_scheme(stored.get("scheme", "")) != cli_scheme
                or pq.public_bytes(stored.get("public", b"")) != pub_bytes
            ):
                raise ValueError("on-chain PqKeyOf binding did not match the bound Sudo PQ key")
            return result

        result = app_ctx.run(submit)
        if candidate_dir is not None:
            pq.save_wallet(
                key, sudo_wallet, destination, password, pq_key_type=cli_scheme, overwrite=True
            )
            import shutil

            shutil.rmtree(candidate_dir, ignore_errors=True)
    except Exception as error:
        app_ctx.output.error(
            f"Sudo PQ key binding failed: {error}",
            note=(
                f"the encrypted candidate is at {candidate_dir or Path(dest_secret.path).parent}. "
                "Check pq-status before retrying."
            ),
        )
        raise typer.Exit(1)
    app_ctx.output.detail(
        "Sudo PQ key bound",
        {**fields, "bound": True, "block_hash": result.block_hash},
    )


_PQ_MNEMONIC_TYPE_HELP = (
    "PQ scheme: ml-dsa-65 (default), ml-dsa-44 (the Sudo scheme), or slh-dsa-shake-128s."
)


def _save_mnemonic_pq_wallet(
    app_ctx: AppContext,
    pq_wallet_name: str,
    migration_type: str,
    overwrite: bool,
    mnemonic: Optional[str],
) -> None:
    """Create (mnemonic is None) or restore a PQ wallet linked to the active wallet's address."""
    import bittensor_core

    from ... import pq_migration as pq
    from ...keyfiles import resolve_key_password

    cli_scheme = pq.normalize_scheme(migration_type)
    if cli_scheme not in pq.SUDO_PQ_SCHEMES:
        app_ctx.output.error("--type must be ml-dsa-44, ml-dsa-65, or slh-dsa-shake-128s")
        raise typer.Exit(2)
    confirm_wallet(app_ctx, help_text="Wallet whose address the PQ key is linked to.")
    source = app_ctx.wallet()
    destination = wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    try:
        pq.check_distinct_wallet_paths(source, destination)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(2)
    secret_file, public_file = pq._role_files(destination)
    if not overwrite and (Path(secret_file.path).exists() or Path(public_file.path).exists()):
        app_ctx.output.error("the PQ wallet already exists; choose a new wallet name")
        raise typer.Exit(1)
    fresh = mnemonic is None
    if fresh:
        mnemonic = bittensor_core.Keypair.generate_mnemonic(24)
    try:
        key = pq.keypair_class(cli_scheme).from_mnemonic(mnemonic)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    if fresh:
        app_ctx.output.mnemonic("PQ wallet", mnemonic)
    password = wallets.resolve_wallet_password(destination, **_unlock_options(app_ctx))
    if password is None:
        password = resolve_key_password(prompt="Enter new PQ wallet password: ", confirm=True)
    if password is None:
        app_ctx.output.error("a password is required for the encrypted PQ wallet")
        raise typer.Exit(1)
    try:
        pq.save_wallet(
            key, source, destination, password, pq_key_type=cli_scheme, overwrite=overwrite
        )
    except (ValueError, OSError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    fields = {
        "pq_wallet": pq_wallet_name,
        "scheme": cli_scheme,
        "address": source.coldkeypub.ss58_address,
        "pq_fingerprint": pq.fingerprint(bytes(key.public_key)),
    }
    app_ctx.output.wallet_detail(
        "created PQ wallet" if fresh else "regenerated PQ wallet",
        fields,
        json_fields={**fields, "mnemonic": mnemonic} if fresh else fields,
    )
    if fresh:
        app_ctx.output.mnemonic_clear_hint()


@app.command("new-pq", rich_help_panel=PANEL_MANAGE)
@with_unlock_globals
def new_pq(
    ctx: typer.Context,
    pq_wallet_name: str = typer.Option(
        ...,
        "--pq-wallet-name",
        "--pq-wallet.name",
        help="Name for the new encrypted PQ wallet.",
    ),
    migration_type: str = typer.Option("ml-dsa-65", "--type", help=_PQ_MNEMONIC_TYPE_HELP),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
):
    """Create a PQ wallet from a fresh 24-word mnemonic, linked to the active wallet's address.

    Prints the mnemonic once; record it, because `wallet regen-pq` restores the same
    key from it. Use the result with `wallet bind-sudo-pq --use-existing`.
    """
    app_ctx: AppContext = ctx_of(ctx)
    _save_mnemonic_pq_wallet(app_ctx, pq_wallet_name, migration_type, overwrite, None)


@app.command("regen-pq", rich_help_panel=PANEL_SECURITY)
@with_unlock_globals
def regen_pq(
    ctx: typer.Context,
    pq_wallet_name: str = typer.Option(
        ...,
        "--pq-wallet-name",
        "--pq-wallet.name",
        help="Name for the restored encrypted PQ wallet.",
    ),
    mnemonic: str = typer.Option(
        None,
        "--mnemonic",
        help="PQ wallet mnemonic. Prompted for securely if omitted; avoid passing on "
        "the command line (it leaks to shell history and the process list).",
    ),
    mnemonic_env: Optional[str] = typer.Option(
        None,
        "--mnemonic-env",
        help="Name of an environment variable holding the PQ wallet mnemonic "
        "(keeps it out of argv).",
    ),
    migration_type: str = typer.Option("ml-dsa-65", "--type", help=_PQ_MNEMONIC_TYPE_HELP),
    overwrite: bool = typer.Option(False, "--overwrite", help=_OVERWRITE_HELP),
):
    """Regenerate a PQ wallet from its mnemonic, linked to the active wallet's address.

    Use the same --type and linked wallet address as when it was created. The linked
    wallet can be a public-address-only wallet (see `wallet regen-coldkeypub`).
    """
    app_ctx: AppContext = ctx_of(ctx)
    warn_argv_secrets(app_ctx.output, {"--mnemonic": mnemonic})
    if mnemonic is not None and mnemonic_env is not None:
        app_ctx.output.error("`--mnemonic` and `--mnemonic-env` are mutually exclusive")
        raise typer.Exit(2)
    if mnemonic_env is not None:
        mnemonic = (os.environ.get(mnemonic_env) or "").strip()
        if not mnemonic:
            app_ctx.output.error(f"environment variable {mnemonic_env!r} is missing or blank")
            raise typer.Exit(2)
    if mnemonic is None:
        if not interactive(app_ctx):
            app_ctx.output.error(
                "missing required option: `--mnemonic`",
                help="pass it explicitly, or run on a terminal to be prompted",
            )
            raise typer.Exit(2)
        mnemonic = typer.prompt("PQ wallet mnemonic", hide_input=True).strip()
    _save_mnemonic_pq_wallet(app_ctx, pq_wallet_name, migration_type, overwrite, mnemonic)


@app.command("recover-pq", rich_help_panel=PANEL_SECURITY)
@with_tx_globals
def recover_pq(
    ctx: typer.Context,
    target: str = typer.Option(
        ...,
        "--target",
        "--address",
        help=(
            "Target account to recover: SS58 native address or 0x EVM H160 "
            "(lost-seed EOA, Safe / smart contract, or EvmAlias)."
        ),
    ),
    migration_type: Optional[str] = typer.Option(
        None,
        "--type",
        help="PQ key scheme: ml-dsa-65 or slh-dsa-shake-128s (default ml-dsa-65).",
    ),
    pq_public: Optional[str] = typer.Option(
        None,
        "--pq-public",
        help=(
            "0x-hex PQ public key provided by the owner "
            "(1,952 bytes for ml-dsa-65, 32 bytes for slh-dsa-shake-128s)."
        ),
    ),
    pq_wallet_name: Optional[str] = typer.Option(
        None,
        "--pq-wallet-name",
        "--pq-wallet.name",
        help="Local encrypted PQ wallet to read from, or create when combined with --generate-pq.",
    ),
    generate_pq: bool = typer.Option(
        False,
        "--generate-pq",
        help="Generate a fresh encrypted PQ wallet linked to --target (requires --pq-wallet-name).",
    ),
    prepare_only: bool = typer.Option(
        False,
        "--prepare-only",
        help=(
            "Generate and save the local PQ wallet without submitting on-chain "
            "(for owners preparing a public key to submit to root governance)."
        ),
    ),
    mapped_ss58_override: Optional[str] = typer.Option(
        None,
        "--mapped-ss58",
        help="Explicit mapped SS58 for offline --prepare-only on an EvmAlias H160.",
    ),
):
    """Bind or replace an account's PQ key through root governance without an owner proof.

    Covers accounts that lost their seed after an EC freeze, Safes / EVM smart contracts,
    and EvmAlias / HashedAccounts owners. Owners can run `--prepare-only --generate-pq`
    to create a local encrypted PQ wallet and print the public key for governance; root
    governance submits `Sudo.sudo(PqKeys.governance_recover(...))` with `--pq-public` or
    a local `--pq-wallet-name`.
    """
    import contextlib

    import bittensor_core

    from ... import pq_migration as pq
    from ...keyfiles import resolve_key_password
    from ...seed_migration import reject_unsupported_tx_options
    from ...signing import resolve_signer
    from ...sp_core import ss58_decode, ss58_encode

    app_ctx: AppContext = ctx_of(ctx)
    if isinstance(migration_type, typer.models.OptionInfo):
        migration_type = migration_type.default
    if isinstance(pq_public, typer.models.OptionInfo):
        pq_public = pq_public.default
    if isinstance(pq_wallet_name, typer.models.OptionInfo):
        pq_wallet_name = pq_wallet_name.default
    if not isinstance(generate_pq, bool):
        generate_pq = bool(generate_pq.default)
    if not isinstance(prepare_only, bool):
        prepare_only = bool(prepare_only.default)
    if isinstance(mapped_ss58_override, typer.models.OptionInfo):
        mapped_ss58_override = mapped_ss58_override.default

    if not prepare_only:
        reject_unsupported_tx_options(app_ctx, "wallet recover-pq")

    try:
        target_kind, _, target_raw, target_display = pq.parse_recovery_target(target)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(2)

    if prepare_only and not generate_pq:
        app_ctx.output.error("--prepare-only requires --generate-pq and --pq-wallet-name")
        raise typer.Exit(2)
    if mapped_ss58_override is not None and (not prepare_only or target_kind != "H160"):
        app_ctx.output.error(
            "--mapped-ss58 is only supported with --prepare-only on an H160 target"
        )
        raise typer.Exit(2)
    if pq_public is not None and pq_wallet_name is not None:
        app_ctx.output.error("choose either --pq-public or --pq-wallet-name, not both")
        raise typer.Exit(2)
    if pq_public is None and pq_wallet_name is None:
        app_ctx.output.error(
            "provide --pq-public 0x... or --pq-wallet-name <name> (optionally with --generate-pq)"
        )
        raise typer.Exit(2)
    if generate_pq and pq_wallet_name is None:
        app_ctx.output.error("--generate-pq requires --pq-wallet-name")
        raise typer.Exit(2)

    destination = None
    if pq_wallet_name is not None:
        destination = wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
        dest_secret, dest_pub = pq._role_files(destination, "coldkey")
        dest_exists = Path(dest_secret.path).exists() or Path(dest_pub.path).exists()
        if generate_pq and dest_exists:
            app_ctx.output.error(
                "refusing to overwrite an existing PQ wallet with --generate-pq",
                note=(
                    "generating a fresh key would destroy any previously saved recovery key "
                    "if an earlier governance recovery transaction lands on-chain"
                ),
                help="choose a distinct --pq-wallet-name or inspect the existing wallet first",
            )
            raise typer.Exit(2)
        if not generate_pq and not dest_exists:
            app_ctx.output.error(
                f"PQ wallet {pq_wallet_name!r} was not found",
                help=(
                    "pass --generate-pq to create a new recovery PQ wallet, or provide --pq-public"
                ),
            )
            raise typer.Exit(1)

    def _validate_offline_mapped_ss58(override: str) -> tuple[str, bool]:
        try:
            raw = bytes(ss58_decode(override.strip()))
        except Exception as error:
            raise ValueError(f"invalid --mapped-ss58 address: {override!r}") from error
        if len(raw) != 32 or raw == bytes(32):
            raise ValueError(f"invalid --mapped-ss58 address: {override!r}")
        legacy = bytes(bittensor_core.evm_mapped_account(target_raw))
        if raw == legacy:
            return ss58_encode(raw, 42), False
        if raw[:20] == target_raw:
            return ss58_encode(raw, 42), True
        raise ValueError(
            f"--mapped-ss58 {override!r} does not match {target_display} "
            "(must be its legacy mirror or an EvmAlias owner with matching 20-byte prefix)"
        )

    def _generate_recovery_key(cli_scheme: str):
        mnemonic = bittensor_core.Keypair.generate_mnemonic(24)
        key = pq.keypair_class(cli_scheme).from_mnemonic(mnemonic)
        return mnemonic, key

    def _display_mnemonic(mnemonic: str) -> None:
        if hasattr(app_ctx.output, "mnemonic"):
            app_ctx.output.mnemonic("Recovered PQ wallet", mnemonic)
        else:
            app_ctx.output.alert("BACK UP THIS NEW PQ WALLET MNEMONIC NOW; it is shown only once.")
            app_ctx.output.message(mnemonic)

    if prepare_only:
        assert destination is not None and pq_wallet_name is not None
        cli_scheme = pq.normalize_scheme(migration_type or "ml-dsa-65")
        try:
            pq.runtime_pq_scheme(cli_scheme)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
        if cli_scheme not in pq.GOVERNANCE_RECOVERY_SCHEMES:
            app_ctx.output.error(
                f"unsupported governance recovery PQ scheme: {cli_scheme!r} "
                "(expected ml-dsa-65 or slh-dsa-shake-128s)"
            )
            raise typer.Exit(2)

        if target_kind == "Native":
            mapped_ss58 = target_display
            is_evm_alias = False
        elif mapped_ss58_override is not None:
            try:
                mapped_ss58, is_evm_alias = _validate_offline_mapped_ss58(mapped_ss58_override)
            except ValueError as error:
                app_ctx.output.error(str(error))
                raise typer.Exit(2)
        else:

            async def resolve_mapping(client):
                return await pq.resolve_h160_mapped_account(client._substrate.raw, target_display)

            mapped_ss58, is_evm_alias = app_ctx.run(resolve_mapping)

        if getattr(app_ctx, "dry_run", False):
            app_ctx.output.detail(
                "PQ governance recovery key preview",
                {
                    "dry_run": True,
                    "prepare_only": True,
                    "target": target_display,
                    "target_kind": target_kind,
                    "mapped_ss58": mapped_ss58,
                    "evm_alias": is_evm_alias,
                    "scheme": cli_scheme,
                    "pq_wallet": pq_wallet_name,
                },
            )
            return

        generated_mnemonic, key = _generate_recovery_key(cli_scheme)
        pub_bytes = bytes(key.public_key)
        _display_mnemonic(generated_mnemonic)
        error_scope = (
            app_ctx.output.with_error_data({"mnemonic": generated_mnemonic})
            if hasattr(app_ctx.output, "with_error_data")
            else contextlib.nullcontext()
        )
        with error_scope:
            password = wallets.resolve_wallet_password(destination, **_unlock_options(app_ctx))
            if password is None:
                password = resolve_key_password(
                    prompt="Enter new PQ wallet password: ", confirm=True
                )
            if password is None:
                app_ctx.output.error("a password is required for the encrypted PQ wallet")
                raise typer.Exit(1)
            pq.save_recovered_wallet(
                key,
                mapped_ss58,
                destination,
                password,
                pq_key_type=cli_scheme,
                overwrite=False,
                h160=target_display if target_kind == "H160" else None,
                evm_alias=is_evm_alias,
            )
        pub_hex = "0x" + pub_bytes.hex()
        gov_cmd = (
            f"btcli wallet recover-pq --target {target_display} "
            f"--type {cli_scheme} --pq-public {pub_hex}"
        )
        prep_fields: dict[str, Any] = {
            "prepare_only": True,
            "target": target_display,
            "target_kind": target_kind,
            "mapped_ss58": mapped_ss58,
            "evm_alias": is_evm_alias,
            "scheme": cli_scheme,
            "pq_wallet": pq_wallet_name,
            "pq_fingerprint": pq.fingerprint(pub_bytes),
            "pq_public": pub_hex,
            "governance_command": gov_cmd,
        }
        if getattr(app_ctx.output, "json_mode", False):
            prep_fields["mnemonic"] = generated_mnemonic
        app_ctx.output.detail("PQ governance recovery key prepared", prep_fields)
        if hasattr(app_ctx.output, "mnemonic_clear_hint"):
            app_ctx.output.mnemonic_clear_hint()
        return

    # Root governance submission path (Sudo.sudo(PqKeys.governance_recover(...))).
    confirm_wallet(app_ctx, help_text="Sudo wallet to sign the governance PQ recovery.")
    sudo_wallet = app_ctx.wallet()
    sudo_address = sudo_wallet.coldkeypub.ss58_address

    async def inspect_chain(client):
        substrate = client._substrate.raw
        sudo_key = await client.query(storage.Sudo.Key)
        if target_kind == "H160":
            mapped_ss58, is_evm_alias = await pq.resolve_h160_mapped_account(
                substrate, target_display
            )
            (
                h160_bound,
                h160_committed,
                native_bound,
                native_committed,
                frozen,
                account_code,
            ) = await asyncio.gather(
                client.query(storage.PqKeys.PqKeyOfH160, [target_display]),
                client.query(storage.PqKeys.PqCommitmentOfH160, [target_display]),
                client.query(storage.PqKeys.PqKeyOf, [mapped_ss58]),
                client.query(storage.PqKeys.PqCommitmentOf, [mapped_ss58]),
                client.query(storage.PqKeys.EcFrozen),
                substrate.query("EVM", "AccountCodes", [target_display]),
            )
            code_bytes = b""
            if isinstance(account_code, str):
                try:
                    code_bytes = bytes.fromhex(account_code.removeprefix("0x"))
                except ValueError:
                    code_bytes = b""
            elif isinstance(account_code, (bytes, bytearray, memoryview, list, tuple)):
                try:
                    code_bytes = bytes(account_code)
                except (TypeError, ValueError):
                    code_bytes = b""
            is_eip7702 = len(code_bytes) == 23 and code_bytes.startswith(b"\xef\x01\x00")
            has_contract_code = bool(code_bytes) and not is_eip7702
        else:
            mapped_ss58 = target_display
            is_evm_alias = False
            has_contract_code = False
            h160_bound = None
            h160_committed = None
            native_bound, native_committed, frozen = await asyncio.gather(
                client.query(storage.PqKeys.PqKeyOf, [mapped_ss58]),
                client.query(storage.PqKeys.PqCommitmentOf, [mapped_ss58]),
                client.query(storage.PqKeys.EcFrozen),
            )
        return (
            sudo_key,
            mapped_ss58,
            is_evm_alias,
            has_contract_code,
            h160_bound,
            h160_committed,
            native_bound,
            native_committed,
            bool(frozen),
        )

    (
        sudo_key,
        mapped_ss58,
        is_evm_alias,
        has_contract_code,
        h160_bound,
        h160_committed,
        native_bound,
        native_committed,
        ec_frozen,
    ) = app_ctx.run(inspect_chain)

    if sudo_key != sudo_address:
        app_ctx.output.error("this wallet is not the on-chain sudo key")
        raise typer.Exit(1)

    raw_public: Optional[bytes] = None
    if pq_public is not None:
        try:
            cli_scheme, _, raw_public = pq.validate_pq_public_key(
                migration_type or "ml-dsa-65", pq_public
            )
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
    elif generate_pq:
        cli_scheme = pq.normalize_scheme(migration_type or "ml-dsa-65")
        try:
            pq.runtime_pq_scheme(cli_scheme)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
    else:
        assert destination is not None
        meta = pq.wallet_public_metadata(destination) or {}
        saved_scheme = pq.wallet_scheme(destination)
        saved_pub = pq.wallet_pq_public_key(destination)
        if not saved_scheme or saved_pub is None:
            app_ctx.output.error(
                f"PQ wallet {pq_wallet_name!r} does not contain a direct PQ public key "
                "(governance recovery requires ml-dsa-65 or slh-dsa-shake-128s)"
            )
            raise typer.Exit(2)
        if migration_type is not None and pq.normalize_scheme(migration_type) != saved_scheme:
            app_ctx.output.error(
                f"--type {migration_type!r} does not match PQ wallet scheme {saved_scheme!r}"
            )
            raise typer.Exit(2)
        try:
            cli_scheme, _, raw_public = pq.validate_pq_public_key(saved_scheme, saved_pub)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
        linked_ss58 = destination.coldkeypub.ss58_address
        if bytes(ss58_decode(linked_ss58)) != bytes(ss58_decode(mapped_ss58)):
            app_ctx.output.error(
                f"PQ wallet {pq_wallet_name!r} is linked to {linked_ss58}, not {mapped_ss58}"
            )
            raise typer.Exit(2)
        if target_kind == "H160" and meta.get("h160"):
            from ...evm.addresses import normalize_h160

            if normalize_h160(str(meta["h160"])) != target_display:
                app_ctx.output.error(
                    f"PQ wallet {pq_wallet_name!r} is linked to H160 {meta['h160']!r}, "
                    f"not {target_display}"
                )
                raise typer.Exit(2)

    if cli_scheme not in pq.GOVERNANCE_RECOVERY_SCHEMES:
        app_ctx.output.error(
            f"unsupported governance recovery PQ scheme: {cli_scheme!r} "
            "(expected ml-dsa-65 or slh-dsa-shake-128s)"
        )
        raise typer.Exit(2)

    replacing_existing = any(
        record is not None
        for record in (native_bound, native_committed, h160_bound, h160_committed)
    )
    preview_fields: dict[str, Any] = {
        "sudo": sudo_address,
        "target": target_display,
        "target_kind": target_kind,
        "mapped_ss58": mapped_ss58,
        "evm_alias": is_evm_alias,
        "is_contract": has_contract_code,
        "scheme": cli_scheme,
        "ec_frozen": ec_frozen,
        "replacing_existing": replacing_existing,
    }
    if raw_public is not None:
        preview_fields["pq_fingerprint"] = pq.fingerprint(raw_public)
    if pq_wallet_name is not None:
        preview_fields["pq_wallet"] = pq_wallet_name

    if getattr(app_ctx, "dry_run", False):
        if raw_public is not None:

            async def compose_preview(client):
                composed = await client.compose(
                    pq.build_governance_recover_call(target_display, cli_scheme, raw_public)
                )
                return "0x" + bytes(composed.data).hex()

            with contextlib.suppress(Exception):
                preview_fields["call_hex"] = app_ctx.run(compose_preview)
        app_ctx.output.detail("PQ governance recovery preview", {"dry_run": True, **preview_fields})
        return

    app_ctx.output.detail("PQ governance recovery", preview_fields)
    if replacing_existing:
        app_ctx.output.alert(
            "This target already has an on-chain PQ key or commitment; governance recovery "
            "will permanently replace it."
        )
    app_ctx.confirm(f"Bind {cli_scheme} PQ key to {target_display} ({target_kind}) through sudo?")

    generated_mnemonic: Optional[str] = None
    if generate_pq:
        assert destination is not None
        generated_mnemonic, key = _generate_recovery_key(cli_scheme)
        raw_public = bytes(key.public_key)
        preview_fields["pq_fingerprint"] = pq.fingerprint(raw_public)
        _display_mnemonic(generated_mnemonic)
        error_scope = (
            app_ctx.output.with_error_data({"mnemonic": generated_mnemonic})
            if hasattr(app_ctx.output, "with_error_data")
            else contextlib.nullcontext()
        )
        with error_scope:
            dest_password = wallets.resolve_wallet_password(destination, **_unlock_options(app_ctx))
            if dest_password is None:
                dest_password = resolve_key_password(
                    prompt="Enter new PQ wallet password: ", confirm=True
                )
            if dest_password is None:
                app_ctx.output.error("a password is required for the encrypted PQ wallet")
                raise typer.Exit(1)
            pq.save_recovered_wallet(
                key,
                mapped_ss58,
                destination,
                dest_password,
                pq_key_type=cli_scheme,
                overwrite=False,
                h160=target_display if target_kind == "H160" else None,
                evm_alias=is_evm_alias,
            )

    assert raw_public is not None
    recover_call = pq.build_governance_recover_call(target_display, cli_scheme, raw_public)
    try:

        async def submit(client):
            inner = await client.compose(recover_call)
            result = await client.submit_call(
                calls.Sudo.sudo(call=inner),
                resolve_signer(
                    sudo_wallet,
                    password=wallets.resolve_wallet_password(
                        sudo_wallet, **_unlock_options(app_ctx)
                    ),
                ),
                shielded=False,
                wait_for_inclusion=True,
                wait_for_finalization=True,
            )
            result.raise_for_failure()

            def _binding_matches(record: Any) -> bool:
                if not isinstance(record, dict):
                    return False
                raw_scheme = record.get("scheme")
                if isinstance(raw_scheme, dict):
                    raw_scheme = next(iter(raw_scheme), None)
                return (
                    isinstance(raw_scheme, str)
                    and pq.normalize_scheme(raw_scheme) == cli_scheme
                    and pq.public_bytes(record.get("public", b"")) == raw_public
                )

            stored_native = await client.query(
                storage.PqKeys.PqKeyOf, [mapped_ss58], block_hash=result.block_hash
            )
            if not _binding_matches(stored_native):
                raise ValueError("on-chain PqKeyOf binding did not match the recovered key")
            if target_kind == "H160":
                stored_h160 = await client.query(
                    storage.PqKeys.PqKeyOfH160, [target_display], block_hash=result.block_hash
                )
                if not _binding_matches(stored_h160):
                    raise ValueError("on-chain PqKeyOfH160 binding did not match the recovered key")
            return result

        result = app_ctx.run(submit)
    except (ValueError, OSError) as error:
        note = (
            "the local PQ wallet was saved; check pq-status before retrying"
            if generated_mnemonic is not None
            else None
        )
        if generated_mnemonic is not None and getattr(app_ctx.output, "json_mode", False):
            app_ctx.output.error(
                f"PQ governance recovery failed: {error}",
                note=note,
                data={"mnemonic": generated_mnemonic},
            )
        else:
            app_ctx.output.error(f"PQ governance recovery failed: {error}", note=note)
        raise typer.Exit(1)

    done_fields: dict[str, Any] = {
        **preview_fields,
        "recovered": True,
        "verified": True,
        "block_hash": result.block_hash,
    }
    if generated_mnemonic is not None and getattr(app_ctx.output, "json_mode", False):
        done_fields["mnemonic"] = generated_mnemonic
    app_ctx.output.detail("PQ governance recovery complete", done_fields)
    if generated_mnemonic is not None and hasattr(app_ctx.output, "mnemonic_clear_hint"):
        app_ctx.output.mnemonic_clear_hint()


@app.command("pq-status", rich_help_panel=PANEL_INFO)
@with_globals
def pq_status(
    ctx: typer.Context,
    address: Optional[str] = typer.Option(
        None, "--ss58", "--address", help="Account to inspect; defaults to this wallet."
    ),
    resolve_rolling_index: bool = typer.Option(
        False,
        "--resolve-rolling-index",
        help="Unlock a matching local p384-rolling wallet to recover a spent rolling index.",
    ),
    hotkey: bool = typer.Option(
        False,
        "--hotkey",
        help="Inspect the wallet hotkey instead of the coldkey.",
    ),
):
    """Show the account's PQ binding, local key match, and chain-wide EC freeze state."""
    from ... import pq_migration as pq
    from ...seed_migration import _optional_query, _stored_rotating_descriptor_bytes
    from ...sp_core import is_hashed_account_key

    app_ctx: AppContext = ctx_of(ctx)
    if not isinstance(resolve_rolling_index, bool):
        resolve_rolling_index = bool(resolve_rolling_index.default)
    if not isinstance(hotkey, bool):
        hotkey = bool(hotkey.default)
    role = "hotkey" if hotkey else "coldkey"
    if address is None:
        if hotkey:
            confirm_wallet(
                app_ctx,
                help_text="Wallet whose hotkey PQ status to inspect.",
                require_coldkey=False,
                hotkey_help="Hotkey whose PQ status to inspect.",
            )
        else:
            confirm_wallet(app_ctx, help_text="Wallet whose PQ status to inspect.")
    address = app_ctx.resolve_address("hotkey_ss58" if hotkey else "coldkey_ss58", address)

    wallet = None
    candidate_pub = None
    local, linked, local_fingerprint = False, False, None
    try:
        candidate = app_ctx.wallet()
        candidate_pub = pq._role_pub(candidate, role) if candidate is not None else None
        if (
            candidate is not None
            and candidate_pub is not None
            and pq.ss58_decode(candidate_pub.ss58_address) == pq.ss58_decode(address)
        ):
            wallet = candidate
            local, linked, local_fingerprint = (
                pq.local_binding(wallet)
                if role == "coldkey"
                else pq.local_binding(wallet, role=role)
            )
    except (AttributeError, FileNotFoundError, OSError, ValueError, TypeError):
        wallet = None
        candidate_pub = None

    async def fetch(client):
        substrate = getattr(getattr(client, "_substrate", None), "raw", None)
        bound, commitment, frozen = await asyncio.gather(
            client.query(storage.PqKeys.PqKeyOf, [address]),
            client.query(storage.PqKeys.PqCommitmentOf, [address]),
            client.query(storage.PqKeys.EcFrozen),
        )
        migrated_flag = (
            await _optional_query(substrate, "PqKeys", "MigratedAccounts", [address])
            if substrate is not None
            else None
        )
        hashed_account = (
            await _optional_query(substrate, "HashedAccounts", "Accounts", [address])
            if substrate is not None
            else None
        )
        return bound, commitment, frozen, migrated_flag, hashed_account

    fetch_result = app_ctx.run(fetch)
    if len(fetch_result) == 5:
        bound, commitment, frozen, migrated_flag, hashed_account = fetch_result
    else:
        bound, commitment, frozen = fetch_result
        migrated_flag, hashed_account = None, None
    rotating_desc = _stored_rotating_descriptor_bytes(hashed_account)
    rotating_scheme = (
        pq.validate_rotating_descriptor(rotating_desc)[0] if rotating_desc is not None else None
    )
    rotating_generation = (
        int(hashed_account["generation"])
        if isinstance(hashed_account, dict) and hashed_account.get("generation") is not None
        else None
    )
    public = (
        pq.public_bytes(bound["public"])
        if isinstance(bound, dict) and bound.get("public") is not None
        else None
    )
    pq_bound_active = public is not None or isinstance(commitment, dict)
    migrated_active = (
        migrated_flag is not None and rotating_desc is not None and not pq_bound_active
    )
    active_rotating_desc = None if pq_bound_active else rotating_desc
    active_rotating_scheme = None if pq_bound_active else rotating_scheme
    active_rotating_generation = None if pq_bound_active else rotating_generation
    commit_alg = None
    if isinstance(commitment, dict):
        raw_alg = commitment.get("alg")
        if isinstance(raw_alg, str):
            commit_alg = raw_alg
        elif isinstance(raw_alg, dict):
            commit_alg = next(iter(raw_alg), None)

    scheme = None
    if migrated_active:
        scheme = rotating_scheme
    elif isinstance(bound, dict) and isinstance(bound.get("scheme"), str):
        scheme = pq.normalize_scheme(bound["scheme"])
    elif isinstance(commit_alg, str):
        scheme = pq.normalize_scheme(commit_alg)

    fp = (
        pq.fingerprint(rotating_desc[2:])
        if migrated_active and rotating_desc is not None
        else (pq.fingerprint(public) if public is not None else None)
    )
    rolling_index = None
    rolling_index_error = None
    rolling_index_note = None
    local_wallet_match = False

    local_scheme = (
        None
        if wallet is None
        else (pq.wallet_scheme(wallet) if role == "coldkey" else pq.wallet_scheme(wallet, role))
    )
    if migrated_active and wallet is not None and candidate_pub is not None:
        if is_hashed_account_key(candidate_pub):
            try:
                local_desc = bytes(candidate_pub.hashed_descriptor)
                local_wallet_match = local_desc == rotating_desc
                local = True
            except (AttributeError, ValueError):
                local_wallet_match = False
    elif local and linked and local_scheme == "p384-rolling" and scheme == "ml-dsa-65":
        expected = (
            pq.commitment(public)
            if public is not None
            else pq.public_bytes(commitment["hash"]).hex()
        )
        metadata = pq.wallet_public_metadata(wallet, role) or {}
        transition_commitment = metadata.get("pqTransitionCommitment")
        if transition_commitment is not None:
            local_wallet_match = transition_commitment == expected
        elif resolve_rolling_index:
            try:
                unlocked = pq.unlock_pq_signer(wallet, role=role, **_unlock_options(app_ctx))
                local_wallet_match = pq.commitment(bytes(unlocked.public_key)) == expected
            except (ValueError, TypeError, OSError) as error:
                local_wallet_match = None
                rolling_index_error = str(error)
        else:
            local_wallet_match = None
            rolling_index_note = "Use --resolve-rolling-index to verify the ML-DSA key."
    elif public is not None:
        local_wallet_match = bool(
            local
            and linked
            and wallet is not None
            and fp is not None
            and local_fingerprint == fp
            and local_scheme == scheme
        )
    elif isinstance(commitment, dict) and scheme == "ml-dsa-65":
        if local and linked and wallet is not None and local_scheme == "ml-dsa-65":
            local_pub = (
                pq.wallet_pq_public_key(wallet)
                if role == "coldkey"
                else pq.wallet_pq_public_key(wallet, role)
            )
            if (
                local_pub is not None
                and commitment.get("hash") is not None
                and pq.commitment(local_pub, "MlDsa65") == pq.public_bytes(commitment["hash"]).hex()
            ):
                local_wallet_match = True
                fp = local_fingerprint
    elif (
        isinstance(commitment, dict)
        and scheme == "p384-rolling"
        and local
        and linked
        and wallet is not None
        and local_scheme == "p384-rolling"
    ):
        expected_hash = (
            pq.public_bytes(commitment["hash"]) if commitment.get("hash") is not None else None
        )
        initial = (
            pq.wallet_initial_commitment(wallet)
            if role == "coldkey"
            else pq.wallet_initial_commitment(wallet, role)
        )
        if expected_hash is not None and initial is not None and initial == expected_hash:
            rolling_index = 0
            local_wallet_match = True
        elif expected_hash is not None and resolve_rolling_index:
            try:
                unlocked = pq.unlock_pq_signer(wallet, role=role, **_unlock_options(app_ctx))
                rolling_key = pq.recover_rolling_keypair(unlocked, expected_hash)
                rolling_index = rolling_key.index
                fp = pq.fingerprint(bytes(rolling_key.public_key))
                local_wallet_match = True
            except (ValueError, TypeError, OSError) as error:
                rolling_index_error = str(error)
        elif expected_hash is not None:
            rolling_index_note = (
                "rolling commitment has advanced past index 0; rerun with "
                "--resolve-rolling-index to unlock and verify the active index"
            )

    fields = {
        "address": address,
        "bound": migrated_active or public is not None or commitment is not None,
        "migrated": migrated_active,
        "rotating_scheme": active_rotating_scheme,
        "rotating_generation": active_rotating_generation,
        "rotating_descriptor": (
            "0x" + active_rotating_desc.hex() if active_rotating_desc is not None else None
        ),
        "scheme": scheme,
        "algorithm": commit_alg,
        "commitment": commitment.get("hash") if isinstance(commitment, dict) else None,
        "rolling_index": rolling_index,
        "pq_fingerprint": fp,
        "local_pq_wallet": local,
        "local_wallet_match": local_wallet_match,
        "ec_frozen": bool(frozen),
    }
    if role != "coldkey":
        fields["role"] = role
    if rolling_index_error is not None:
        fields["rolling_index_error"] = rolling_index_error
    if rolling_index_note is not None:
        fields["rolling_index_note"] = rolling_index_note
    if frozen and not fields["bound"]:
        fields["note"] = (
            "Chain-wide EC freeze is active; migrate with a ZK proof (`btcli wallet migrate --zk` "
            "or `--ledger`) or request root governance recovery (`btcli wallet recover-pq`) "
            "if the original seed is lost."
        )

    app_ctx.output.detail("PQ migration status", fields)


@app.command("transfer", rich_help_panel=PANEL_OPS)
@with_tx_globals
def wallet_transfer(
    ctx: typer.Context,
    dest_ss58: Optional[str] = typer.Option(
        None, address_cli_name("dest_ss58"), help=ss58_param_help("dest_ss58")
    ),
    amount_tao: Optional[str] = typer.Option(
        None,
        "--amount-tao",
        "--amount",
        help="Amount to send, in TAO. Pass `all` for the entire transferable balance.",
    ),
    all_amount: bool = typer.Option(
        False, "--all", help="Send the entire transferable balance (same as `--amount all`)."
    ),
    hashed_descriptor: Optional[str] = typer.Option(
        None,
        "--hashed-descriptor",
        help="Compatibility option for an old hashed SS58 destination; complete receiving "
        "addresses include this information automatically.",
    ),
):
    """Transfer TAO to another coldkey.

    On a terminal you can omit `--dest` and `--amount`: the CLI lists address-book
    contacts and other wallets, then asks for the amount. `--dest` is a coldkey
    (receiving address, ss58, address-book name, or local wallet name), not a hotkey.
    """
    app_ctx: AppContext = ctx_of(ctx)
    answers: dict = {"dest_ss58": dest_ss58}
    if dest_ss58 is None:
        fill_missing(app_ctx, [dest_account_spec()], answers)
    dest = app_ctx.resolve_address("dest_ss58", answers["dest_ss58"])
    if dest is None:
        app_ctx.output.error(
            "missing required option: `--dest`",
            help="pass a destination account, or run on a terminal to pick one",
        )
        raise typer.Exit(2)
    amount = resolve_all_amount(app_ctx, amount_tao, all_amount, flag="--amount")
    app_ctx.submit(Transfer(dest_ss58=dest, amount_tao=amount, hashed_descriptor=hashed_descriptor))


@app.command("inspect", rich_help_panel=PANEL_INFO)
@with_globals
def wallet_inspect(
    ctx: typer.Context,
    coldkey_ss58: Optional[str] = typer.Option(
        None, address_cli_name("coldkey_ss58"), help=ss58_param_help("coldkey_ss58")
    ),
    show_dust: bool = typer.Option(
        False,
        "--dust",
        help="Also show dust subnets and positions (spot value < τ0.001). "
        "JSON always includes them.",
    ),
):
    """Detailed wallet view: balance, stake, delegation, identity.

    Accrued basket yield is listed under the stake total (not inside netuid
    0). Auto-claim is off — realize it with ``btcli root claim``.
    """
    app_ctx: AppContext = ctx_of(ctx)
    if coldkey_ss58 is None:
        confirm_wallet(app_ctx, help_text="Wallet to inspect.")
    owner = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)
    known_names = local_address_names(app_ctx.wallet_path)

    async def _fetch(client):
        data, valuation = await wallet_inspect_data(client, app_ctx.wallet_name, owner)
        hotkeys = (
            [s["hotkey"] for s in data["stakes"]]
            + [d["delegate_hotkey"] for d in data["delegations"]]
            + [b["hotkey"] for b in data["baskets"]]
        )
        unnamed = [hk for hk in hotkeys if hk not in known_names]
        return data, valuation, await chain_identity_names(client, unnamed)

    data, valuation, identity_names = app_ctx.run(_fetch)
    out = app_ctx.output
    if out.json_mode:
        out.value(data)
        return

    out.detail(None, human_balance_fields(data["balance"]))

    out.message("")
    takes = {(d["netuid"], d["delegate_hotkey"]): d["take"] for d in data["delegations"]}
    groups = netuid_groups(valuation.positions, valuation, known_names, identity_names, takes=takes)
    shown_groups, dust_groups = (groups, []) if show_dust else split_dust(groups)
    out.stake_table(
        STAKE_LIST_TITLE,
        shown_groups,
        data["stakes"],
        valuation.stake_value,
        root_yield=root_yield_record(data["accrued_basket_yield"], data["root_staked"]),
    )
    if dust_groups:
        out.message(dust_note(dust_groups))

    if data["baskets"]:
        out.message("")
        basket_rows = []
        for record in data["baskets"]:
            hotkey = record["hotkey"]
            lifetime = record["lifetime_return"]
            basket_rows.append(
                [
                    known_names.get(hotkey) or identity_names.get(hotkey) or "—",
                    f"{record['beta']:,.9f}",
                    f"{record['beta_price_tao']:.6f}",
                    str(record["claimable"]),
                    f"{record['fund_share']:.4%}",
                    f"{lifetime:.4f}x" if lifetime is not None else "—",
                    hotkey,
                ]
            )
        out.columns(
            "beta baskets (root dividends escrowed per validator)",
            [
                "validator",
                "beta (β)",
                "τ/β",
                "claimable (τ)",
                "fund share",
                "lifetime",
                "hotkey",
            ],
            basket_rows,
            data["baskets"],
            right_align={1, 2, 3, 4, 5},
            footer="[dim]beta grows with accruals and shrinks with claims; τ/β is the fund's "
            "realizable price (par 1.0 at inception); claim with `btcli root claim`[/dim]",
        )

    out.message("")
    if data["identity"]:
        out.detail("identity", data["identity"])
    else:
        out.message("[dim]no on-chain identity[/dim]")


@app.command("set-identity", rich_help_panel=PANEL_IDENTITY)
@with_tx_globals
def set_identity(
    ctx: typer.Context,
    name: Optional[str] = typer.Option(None, "--name", help=SetIdentity.field_help("name")),
    url: Optional[str] = typer.Option(None, "--url", help=SetIdentity.field_help("url")),
    description: Optional[str] = typer.Option(
        None, "--description", help=SetIdentity.field_help("description")
    ),
    github_repo: Optional[str] = typer.Option(
        None, "--github-repo", help=SetIdentity.field_help("github_repo")
    ),
    image: Optional[str] = typer.Option(None, "--image", help=SetIdentity.field_help("image")),
    discord: Optional[str] = typer.Option(
        None, "--discord", help=SetIdentity.field_help("discord")
    ),
    additional: Optional[str] = typer.Option(
        None, "--additional", help=SetIdentity.field_help("additional")
    ),
):
    """Set on-chain identity for the wallet coldkey.

    The identity is public and stored on chain. Every field not passed as a
    flag is prompted for interactively, with Enter keeping its current value.
    """
    app_ctx: AppContext = ctx_of(ctx)
    confirm_wallet(app_ctx, help_text="Wallet whose coldkey identity to set.")
    # Same precedence as the write path: `-w <multisig>` means the multisig
    # account, even if a wallet dir shares the name.
    owner = (
        app_ctx._saved_multisig_address(app_ctx.wallet_name)
        or app_ctx.wallet().coldkeypub.ss58_address
    )
    current = app_ctx.run(lambda c: c.read("identity", coldkey_ss58=owner)) or {}

    out = app_ctx.output
    if not out.json_mode:
        if current:
            out.detail("current identity", current)
        else:
            out.message("[dim]no on-chain identity yet[/dim]")

    def current_value(field: str) -> str:
        return str(current.get(field) or "")

    fields = {
        "name": name,
        "url": url,
        "description": description,
        "github_repo": github_repo,
        "image": image,
        "discord": discord,
        "additional": additional,
    }
    specs = [
        PromptSpec(
            field=field,
            flag="--" + field.replace("_", "-"),
            help=SetIdentity.field_help(field),
            parse=lambda _app_ctx, raw: raw,
            # Enter keeps the current value; the name has no fallback when
            # there is no identity yet, so it stays required.
            default=(current_value(field) or None) if field == "name" else current_value(field),
        )
        for field, value in fields.items()
        if value is None
    ]
    fill_missing(app_ctx, specs, fields)
    # Non-interactive sessions keep the current (or empty) value for omitted flags.
    for field, value in fields.items():
        if value is None:
            fields[field] = current_value(field)

    app_ctx.submit(SetIdentity(**fields))


@app.command("get-identity", rich_help_panel=PANEL_IDENTITY)
@with_globals
def get_identity(
    ctx: typer.Context,
    coldkey_ss58: Optional[str] = typer.Option(
        None, address_cli_name("coldkey_ss58"), help=ss58_param_help("coldkey_ss58")
    ),
):
    """Show on-chain identity for a coldkey."""
    app_ctx: AppContext = ctx_of(ctx)
    owner = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)
    identity = app_ctx.run(lambda c: c.read("identity", coldkey_ss58=owner))
    app_ctx.output.detail("identity", identity)


@app.command("associate-hotkey", rich_help_panel=PANEL_OPS)
@with_tx_globals
def associate_hotkey(
    ctx: typer.Context,
    hotkey_ss58: Optional[str] = typer.Option(
        None, address_cli_name("hotkey_ss58"), help=ss58_param_help("hotkey_ss58")
    ),
):
    """Associate a hotkey with the wallet coldkey on chain."""
    app_ctx: AppContext = ctx_of(ctx)
    hotkey = app_ctx.resolve_address("hotkey_ss58", hotkey_ss58)
    app_ctx.submit(AssociateHotkey(hotkey_ss58=hotkey))


@app.command("swap-hotkey", rich_help_panel=PANEL_SECURITY)
@with_tx_globals
def swap_hotkey(
    ctx: typer.Context,
    new_hotkey_ss58: str = typer.Option(
        ..., address_cli_name("new_hotkey_ss58"), help=ss58_param_help("new_hotkey_ss58")
    ),
    netuid: Optional[int] = typer.Option(
        None,
        "--netuid",
        help="Only swap the hotkey's registration on this subnet. "
        "Omit to swap it across all subnets.",
    ),
):
    """Swap a registered hotkey for a new one.

    Moves the old hotkey's registrations and stake to the new hotkey, signed
    by the owning coldkey. Use this to rotate a hotkey you suspect is
    compromised without touching the coldkey.
    """
    app_ctx: AppContext = ctx_of(ctx)
    new_hotkey = app_ctx.resolve_address("hotkey_ss58", new_hotkey_ss58)
    app_ctx.submit(SwapHotkey(new_hotkey_ss58=new_hotkey, netuid=netuid))


@app.command("swap-coldkey", rich_help_panel=PANEL_SECURITY)
@with_tx_globals
def swap_coldkey(
    ctx: typer.Context,
    new_coldkey_ss58: str = typer.Option(
        ..., address_cli_name("new_coldkey_ss58"), help=ss58_param_help("new_coldkey_ss58")
    ),
    confirm_destination: Optional[str] = typer.Option(
        None, "--confirm-destination", help="Independently confirm the full destination address."
    ),
    hashed_descriptor: Optional[str] = typer.Option(
        None,
        "--hashed-descriptor",
        help="Compatibility option for an old hashed SS58 destination; complete receiving "
        "addresses include this information automatically.",
    ),
):
    """Swap the coldkey to a new coldkey.

    Moves the coldkey's balance, stake, and subnet ownership to the new
    coldkey in one call and charges the key swap cost. This is irreversible.
    Reserved TAO, such as proxy deposits, and proxy grants stay with the old coldkey.
    """
    app_ctx: AppContext = ctx_of(ctx)
    new_coldkey = app_ctx.resolve_address("coldkey_ss58", new_coldkey_ss58)
    confirm_wallet(
        app_ctx,
        help_text="Wallet whose coldkey is swapped.",
        require_coldkey=True,
    )
    if not app_ctx.dry_run:
        if confirm_destination is None and interactive(app_ctx):
            app_ctx.output.message(
                f"This irreversible swap moves ownership immediately to {new_coldkey}."
            )
            confirm_destination = typer.prompt("Retype the destination address", err=True)
        try:
            confirmed = confirm_destination is not None and (
                ss58_decode(parse_recipient(confirm_destination.strip()).account)
                == ss58_decode(parse_recipient(new_coldkey).account)
            )
        except ValueError:
            confirmed = False
        if not confirmed:
            app_ctx.output.error("pass the matching address with --confirm-destination")
            raise typer.Exit(2)
    controller_wallet = app_ctx.wallet_name
    result = app_ctx.submit(
        SwapColdkey(new_coldkey_ss58=new_coldkey, hashed_descriptor=hashed_descriptor)
    )
    if result is not None:
        from ..protected import offer_post_migration_funding

        offer_post_migration_funding(app_ctx, result.events, controller_wallet=controller_wallet)


@app.command("swap-check", rich_help_panel=PANEL_SECURITY)
@with_globals
def swap_check(
    ctx: typer.Context,
    coldkey_ss58: Optional[str] = typer.Option(
        None, address_cli_name("coldkey_ss58"), help=ss58_param_help("coldkey_ss58")
    ),
):
    """Check a coldkey swap announced before announcements closed, and the recovery lock."""
    app_ctx: AppContext = ctx_of(ctx)
    owner = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)

    async def _status(client):
        announcement = await client.read("coldkey_swap_announcement", coldkey_ss58=owner)
        if announcement is None:
            return None, None
        return announcement, await client.block()

    announcement, current_block = app_ctx.run(_status)
    if announcement is None:
        app_ctx.output.detail("coldkey swap status", {"status": "none"})
        return
    if announcement["execute_block"] is None:
        locked = announcement["recovery_locked"]
        app_ctx.output.detail(
            "coldkey swap status",
            {
                "status": "recovery locked (no announcement)" if locked else "disputed",
                "recovery_locked": locked,
                "next step": "contact the runtime maintainers for root recovery",
            },
        )
        return

    blocks_remaining = announcement["execute_block"] - current_block
    if announcement["disputed"]:
        executable = "blocked pending root recovery"
    elif blocks_remaining <= 0:
        executable = "now (waiting period elapsed)"
    else:
        wait = timedelta(seconds=blocks_remaining * BLOCKTIME)
        eta = datetime.now().astimezone() + wait
        if wait >= timedelta(minutes=1):
            rounded = timedelta(minutes=round(wait.total_seconds() / 60))
        else:
            rounded = wait
        executable = f"in ~{format_duration(rounded)} ({eta:%Y-%m-%d %H:%M %Z})"

    app_ctx.output.detail(
        "coldkey swap status",
        {
            "execute_block": announcement["execute_block"],
            "current_block": current_block,
            "blocks_remaining": max(0, blocks_remaining),
            "executable": executable,
            "new_coldkey_hash": announcement["new_coldkey_hash"],
            "disputed": announcement["disputed"],
            "dispute_block": announcement["dispute_block"],
            "recovery_locked": announcement["recovery_locked"],
            "next step": (
                "contact the runtime maintainers for root recovery"
                if announcement["disputed"]
                else "finish with btcli tx swap-coldkey-announced using the original destination"
            ),
        },
    )


app.add_typer(keychain_app, name="keychain", rich_help_panel=PANEL_SECURITY)
