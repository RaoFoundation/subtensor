"""Post-quantum H160 binding and authorization commands.

H160-specific derivation stays here; encrypted wallets and full-payload signing
reuse the shared PQ migration wallet and signer.
"""

from __future__ import annotations

import contextlib
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Optional

import bittensor_core
import typer

from .... import wallets
from ...._transport.codec import ss58_decode, ss58_encode
from ....balance import Balance
from ....evm import precompiles as evm_precompiles
from ....evm.addresses import is_h160, normalize_h160, resolve_evm_recipient
from ....evm.rpc import balance_to_wei
from ....pq_evm import (
    evm_execution_succeeded,
    pq_public,
    submit_pq_call,
    submit_unsigned,
    wallet_keyfile,
)
from ....pq_migration import (
    PqMigrationSigner,
    commitment,
    encode_rotating_descriptor,
    is_pq_wallet,
    save_wallet,
)
from ....pq_migration import (
    verify_binding as verify_pq_binding,
)
from ....seed_migration import (
    h160_commitment_links_match,
    h160_status,
    match_existing_binding,
    normalize_account_value,
    reject_unsupported_tx_options,
)
from ....signing import WalletSigner
from ....sp_core import Keypair, is_hashed_account_key
from ...context import ctx_of
from ...globals import with_globals, with_tx_globals
from ...prompt import interactive
from ._shared import PANEL_KEYS, PANEL_MONEY

_HEX = set("0123456789abcdefABCDEF")
_U64_MAX = (1 << 64) - 1
_U256_MAX = (1 << 256) - 1


def register(app: typer.Typer) -> None:
    app.command("bind", rich_help_panel=PANEL_KEYS)(bind)
    app.command("transfer", rich_help_panel=PANEL_MONEY)(transfer)


def _u256_limbs(value: int, name: str) -> list[int]:
    """Validate an unsigned 256-bit integer and encode as four little-endian u64 limbs."""
    if isinstance(value, bool) or not isinstance(value, int) or not (0 <= value <= _U256_MAX):
        raise ValueError(f"{name} must be an integer in [0, 2^256 - 1]")
    return [(value >> (64 * index)) & _U64_MAX for index in range(4)]


def _validate_gas_limit(gas_limit: int) -> int:
    if (
        isinstance(gas_limit, bool)
        or not isinstance(gas_limit, int)
        or not (0 <= gas_limit <= _U64_MAX)
    ):
        raise ValueError("gas_limit must be an integer in [0, 2^64 - 1]")
    return gas_limit


def _secret(stdin: bool, prompt: str, *, allow_empty: bool = False) -> str:
    if stdin:
        line = sys.stdin.readline()
        if line == "":
            raise ValueError(f"unexpected EOF while reading {prompt}")
        value = line.rstrip("\r\n")
        if not value and not allow_empty:
            raise ValueError(f"{prompt} cannot be empty")
        return value
    if not sys.stdin.isatty():
        raise typer.BadParameter("secret input requires a terminal or its --*-stdin flag")
    value = (
        typer.prompt(prompt, hide_input=True, default="")
        if allow_empty
        else typer.prompt(prompt, hide_input=True)
    )
    if not value and not allow_empty:
        raise ValueError(f"{prompt} cannot be empty")
    return value


def _path(index: Optional[int], path: Optional[str]) -> str:
    if index is not None and path is not None:
        raise typer.BadParameter("--index and --path are mutually exclusive")
    return path or bittensor_core.evm_path(index or 0)


def _password(app_ctx: Any, *, stdin: bool = False, confirm: bool = False) -> str:
    if stdin:
        if confirm:
            first = _secret(True, "PQ keyfile password")
            second = _secret(True, "PQ keyfile password confirmation")
            if first != second:
                raise ValueError("PQ keyfile passwords do not match")
            return first
        return _secret(True, "PQ keyfile password")
    # EVM PQ secrets never come from argv, environment variables, password
    # files, or keychain helpers; reuse the shared signer with this explicit
    # password rather than its general-purpose environment lookup.
    if not interactive(app_ctx):
        raise ValueError("PQ keyfile password requires --pq-wallet-password-stdin or a terminal")
    password = typer.prompt("PQ keyfile password", hide_input=True, confirmation_prompt=confirm)
    if not password:
        raise ValueError("PQ keyfile password cannot be empty")
    return password


def _keyfile(app_ctx: Any, name: str) -> Path:
    return wallet_keyfile(app_ctx.wallet_path, name)


def _wallet(app_ctx: Any, name: str):
    return wallets.open_wallet(name=name, path=app_ctx.wallet_path)


def _signer(wallet: Any, password: Optional[str]) -> PqMigrationSigner:
    return PqMigrationSigner(wallet, password=password)


def _h160(value: str) -> tuple[str, bytes]:
    normalized = normalize_h160(value)
    return normalized, bytes.fromhex(normalized[2:])


def _hex(value: str, name: str, length: Optional[int] = None) -> bytes:
    text = value.removeprefix("0x")
    if len(text) % 2 or not set(text) <= _HEX or (length is not None and len(text) != 2 * length):
        raise typer.BadParameter(f"{name} must be an even-length 0x-hex value")
    return bytes.fromhex(text)


def _binding_fields(binding: Any) -> Optional[dict[str, Any]]:
    if binding is None:
        return None
    return {"scheme": binding.get("scheme"), "pq_key": "0x" + pq_public(binding).hex()}


async def _chain_genesis(client: Any) -> bytes:
    return bytes.fromhex((await client._substrate.raw.genesis_hash()).removeprefix("0x"))


def _mapped_ss58(mapped: bytes) -> str:
    return ss58_encode(mapped)


def _evm_failure_reason(result: Any) -> Optional[str]:
    for entry in getattr(result, "events", None) or ():
        event = entry.get("event", entry) if isinstance(entry, dict) else {}
        if event.get("module_id") == "EVM" and event.get("event_id") == "ExecutedFailed":
            attrs = event.get("attributes")
            if isinstance(attrs, dict) and attrs.get("exit_reason") is not None:
                return str(attrs["exit_reason"])
            if attrs is not None:
                return str(attrs)
            return "ExecutedFailed"
    return None


async def _query_binding_pair(client: Any, h160: str, mapped_ss58: str, block_hash: Optional[str]):
    if block_hash is None:
        return (
            await client.query(("PqKeys", "PqKeyOfH160"), [h160]),
            await client.query(("PqKeys", "PqCommitmentOfH160"), [h160]),
            await client.query(("PqKeys", "PqKeyOf"), [mapped_ss58]),
            await client.query(("PqKeys", "PqCommitmentOf"), [mapped_ss58]),
        )
    return (
        await client.query(("PqKeys", "PqKeyOfH160"), [h160], block_hash=block_hash),
        await client.query(("PqKeys", "PqCommitmentOfH160"), [h160], block_hash=block_hash),
        await client.query(("PqKeys", "PqKeyOf"), [mapped_ss58], block_hash=block_hash),
        await client.query(("PqKeys", "PqCommitmentOf"), [mapped_ss58], block_hash=block_hash),
    )


async def _query_commitment_links(
    client: Any, h160: str, mapped_ss58: str, block_hash: Optional[str]
):
    if block_hash is None:
        return (
            await client.query(("PqKeys", "PqCommitmentAccountOfH160"), [h160]),
            await client.query(("PqKeys", "PqCommitmentH160OfAccount"), [mapped_ss58]),
        )
    return (
        await client.query(("PqKeys", "PqCommitmentAccountOfH160"), [h160], block_hash=block_hash),
        await client.query(
            ("PqKeys", "PqCommitmentH160OfAccount"), [mapped_ss58], block_hash=block_hash
        ),
    )


async def _bind_precheck(client: Any, h160: str, mapped: bytes) -> Optional[dict[str, Any]]:
    mapped_ss58 = _mapped_ss58(mapped)
    raw = getattr(getattr(client, "_substrate", None), "raw", None)
    finalized_hash: Optional[str] = None
    if raw is not None and hasattr(raw, "get_chain_finalised_head"):
        finalized_hash = await raw.get_chain_finalised_head()

    bound, committed, mapped_bound, mapped_committed = await _query_binding_pair(
        client, h160, mapped_ss58, finalized_hash
    )
    h160_existing = bound is not None or committed is not None
    mapped_existing = mapped_bound is not None or mapped_committed is not None
    if h160_existing != mapped_existing:
        raise ValueError("the H160 and mapped-account PQ bindings are inconsistent")
    if h160_existing:
        # Allow deterministic wallet restoration even while EcFrozen is active (#32),
        # but only from finalized chain state (#83).
        return {
            "bound": bound,
            "committed": committed,
            "mapped_bound": mapped_bound,
            "mapped_committed": mapped_committed,
        }
    if finalized_hash is not None:
        (
            best_bound,
            best_committed,
            best_mapped_bound,
            best_mapped_committed,
        ) = await _query_binding_pair(client, h160, mapped_ss58, None)
        if any(
            record is not None
            for record in (best_bound, best_committed, best_mapped_bound, best_mapped_committed)
        ):
            raise ValueError(
                "an unfinalized PQ binding is present in the best block; "
                "wait for finalization before retrying"
            )
    if await client.query(("PqKeys", "EcFrozen")):
        raise ValueError(
            "PQ H160 binding is frozen; use `btcli evm migrate` with a seed proof or request "
            "root governance recovery (`btcli wallet recover-pq`)"
        )
    recipient = await resolve_evm_recipient(client._substrate, h160)
    if bytes.fromhex(ss58_decode(recipient.account)) != mapped:
        raise ValueError(
            "an existing hashed alias makes this H160 ineligible for self-service binding; "
            "use root governance recovery (`btcli wallet recover-pq`) if H160 PQ binding is needed"
        )
    return None


async def _inspect_one_sided_binding(
    client: Any, h160: str, mapped: bytes, *, missing_commitment_links: bool = False
) -> dict[str, Any]:
    mapped_ss58 = _mapped_ss58(mapped)
    raw = getattr(getattr(client, "_substrate", None), "raw", None)
    finalized_hash: Optional[str] = None
    if raw is not None and hasattr(raw, "get_chain_finalised_head"):
        finalized_hash = await raw.get_chain_finalised_head()
    bound, committed, mapped_bound, mapped_committed = await _query_binding_pair(
        client, h160, mapped_ss58, finalized_hash
    )
    if await client.query(("PqKeys", "EcFrozen")):
        if missing_commitment_links:
            raise ValueError(
                "PQ H160 binding is frozen; repair the incomplete commitment links using "
                "`btcli evm migrate`"
            )
        raise ValueError(
            "PQ H160 binding is frozen; repair the one-sided binding using `btcli evm migrate`"
        )
    recipient = await resolve_evm_recipient(client._substrate, h160)
    if bytes.fromhex(ss58_decode(recipient.account)) != mapped:
        raise ValueError(
            "an existing hashed alias makes this H160 ineligible for self-service binding; "
            "use root governance recovery (`btcli wallet recover-pq`) if H160 PQ binding is needed"
        )
    return {
        "bound": bound,
        "committed": committed,
        "mapped_bound": mapped_bound,
        "mapped_committed": mapped_committed,
        "one_sided": True,
        "missing_commitment_links": missing_commitment_links,
    }


async def _bind_precheck_for_bind(
    client: Any, h160: str, mapped: bytes
) -> Optional[dict[str, Any]]:
    try:
        existing = await _bind_precheck(client, h160, mapped)
    except ValueError as error:
        if "inconsistent" not in str(error):
            raise
        return await _inspect_one_sided_binding(client, h160, mapped)
    if existing is None:
        return None
    if existing["committed"] is not None or existing["mapped_committed"] is not None:
        mapped_ss58 = _mapped_ss58(mapped)
        raw = getattr(getattr(client, "_substrate", None), "raw", None)
        finalized_hash: Optional[str] = None
        if raw is not None and hasattr(raw, "get_chain_finalised_head"):
            finalized_hash = await raw.get_chain_finalised_head()
        link_account, link_h160 = await _query_commitment_links(
            client, h160, mapped_ss58, finalized_hash
        )
        if not h160_commitment_links_match(link_account, link_h160, mapped_ss58, h160):
            return await _inspect_one_sided_binding(
                client, h160, mapped, missing_commitment_links=True
            )
    return existing


async def _bind_chain(
    client: Any,
    app_ctx: Any,
    derivation: dict[str, Any],
    *,
    allow_one_sided: bool = False,
):
    h160 = "0x" + derivation["h160"].hex()
    if allow_one_sided:
        await _bind_precheck_for_bind(client, h160, derivation["mapped_account"])
    else:
        await _bind_precheck(client, h160, derivation["mapped_account"])
    if getattr(app_ctx, "dry_run", False):
        return {"dry_run": True, "address": h160}
    migration_type = derivation["migration_type"]
    committed = migration_type is not None
    if committed:
        algorithm = "P384Rolling" if migration_type == "p384-rolling" else "MlDsa65"
        commit_hash = derivation.get("commitment_hash") or bytes.fromhex(
            commitment(derivation["pq_public"], algorithm)
        )
        binding_commitment = {
            "alg": algorithm,
            "hash": commit_hash,
        }
        call = await client._substrate.raw.compose_call(
            "PqKeys",
            "bind_h160_with_commitment",
            {
                "address": derivation["h160"],
                "commitment": binding_commitment,
                "eth_signature": derivation["eth_signature"],
            },
        )
    else:
        call = await client._substrate.raw.compose_call(
            "PqKeys",
            "bind_h160_with_ec_signature",
            {
                "address": derivation["h160"],
                "scheme": "MlDsa65",
                "pq_public": derivation["pq_public"],
                "eth_signature": derivation["eth_signature"],
                "pq_signature": derivation["pq_signature"],
            },
        )
    result = await submit_unsigned(client, call)
    if not result.success:
        raise ValueError(f"binding failed: {result.message}")
    storage = "PqCommitmentOfH160" if committed else "PqKeyOfH160"
    native_storage = "PqCommitmentOf" if committed else "PqKeyOf"
    mapped_ss58 = _mapped_ss58(derivation["mapped_account"])
    h160_record = await client.query(("PqKeys", storage), [h160], block_hash=result.block_hash)
    mapped_record = await client.query(
        ("PqKeys", native_storage),
        [mapped_ss58],
        block_hash=result.block_hash,
    )
    if committed:
        link_account, link_h160 = await _query_commitment_links(
            client, h160, mapped_ss58, result.block_hash
        )
        expected = {
            "alg": binding_commitment["alg"],
            "hash": "0x" + binding_commitment["hash"].hex(),
        }
        valid = h160_record == mapped_record == expected and h160_commitment_links_match(
            link_account, link_h160, mapped_ss58, h160
        )
    else:
        expected = derivation["pq_public"]
        valid = pq_public(h160_record) == expected and pq_public(mapped_record) == expected
    if not valid:
        raise ValueError("on-chain PQ binding verification failed")
    fields: dict[str, Any] = {
        "address": h160,
        "mapped_ss58": ss58_encode(derivation["mapped_account"]),
        "algorithm": binding_commitment["alg"] if committed else "MlDsa65",
        "commitment": "0x" + binding_commitment["hash"].hex() if committed else None,
        "block_hash": result.block_hash,
        "verified": True,
    }
    if migration_type != "p384-rolling" and derivation.get("pq_public"):
        fields["pq_key"] = "0x" + derivation["pq_public"].hex()
    return fields


def _read_saved_evm_pq_commitment(
    destination: Any,
    *,
    h160_hex: str,
    migration_type: str,
    password: str | None,
) -> tuple[bytes, Optional[bytes]]:
    """Read and validate the saved local PQ wallet's commitment for external EIP-191 binding."""
    secret_path = Path(destination.coldkey_file.path)
    pub_path = Path(destination.coldkeypub_file.path)
    if not secret_path.is_file() or not pub_path.is_file():
        raise ValueError(
            f"PQ wallet {destination.name!r} was not found; run `--prepare-message` first "
            "to generate and save the local PQ wallet"
        )
    meta = json.loads(pub_path.read_text())
    saved_h160 = meta.get("h160") or meta.get("evmAddress")
    if not saved_h160 or normalize_h160(saved_h160) != h160_hex:
        raise ValueError(
            f"PQ wallet {destination.name!r} is linked to {saved_h160!r}, not {h160_hex}"
        )
    saved_type = meta.get("pqKeyType")
    if saved_type != migration_type:
        raise ValueError(
            f"PQ wallet {destination.name!r} has scheme {saved_type!r}, not {migration_type!r}"
        )
    mapped = bytes(bittensor_core.evm_mapped_account(bytes.fromhex(h160_hex[2:])))
    if bytes.fromhex(ss58_decode(destination.coldkeypub.ss58_address)) != mapped:
        raise ValueError("public keyfile does not match the expected mapped account")
    # A dry-run can preview public data without unlocking. Preparing a message
    # for signing and submitting it both require an authenticated keyfile.
    private_signer = (
        bittensor_core.PqMigrationSigner.from_keyfile(str(secret_path), password, mapped)
        if password is not None
        else None
    )
    if migration_type == "p384-rolling":
        raw_commit = meta.get("pqInitialCommitment")
        if not raw_commit:
            raise ValueError("PQ wallet is missing pqInitialCommitment metadata")
        commit_bytes = bytes.fromhex(str(raw_commit).removeprefix("0x"))
        if len(commit_bytes) != 32:
            raise ValueError("PQ wallet pqInitialCommitment must be 32 bytes")
        if (
            private_signer is not None
            and bytes(private_signer.p384_rolling_keypair(0).commitment) != commit_bytes
        ):
            raise ValueError("saved rolling commitment does not match the encrypted PQ keyfile")
        return commit_bytes, None
    raw_pub = meta.get("pqPublicKey")
    if not raw_pub:
        raise ValueError("PQ wallet is missing pqPublicKey metadata")
    pq_pub_bytes = bytes.fromhex(str(raw_pub).removeprefix("0x"))
    if private_signer is not None and bytes(private_signer.public_key) != pq_pub_bytes:
        raise ValueError("saved ML-DSA public key does not match the encrypted PQ keyfile")
    return bytes.fromhex(commitment(pq_pub_bytes, "MlDsa65")), pq_pub_bytes


@with_tx_globals
def bind(
    ctx: typer.Context,
    pq_wallet_name: str = typer.Option(
        "pq_evm", "--pq-wallet.name", help="Encrypted PQ wallet name."
    ),
    migration_type: str = typer.Option("ml-dsa-65", "--type"),
    index: Optional[int] = typer.Option(
        None, "--index", min=0, help="BIP44 Ethereum account index."
    ),
    path: Optional[str] = typer.Option(
        None, "--path", help="BIP32 path (default m/44'/60'/0'/0/0)."
    ),
    private_key_stdin: bool = typer.Option(
        False, "--private-key-stdin", help="Read a raw 32-byte secp256k1 key from stdin."
    ),
    mnemonic_stdin: bool = typer.Option(
        False, "--mnemonic-stdin", help="Read a BIP39 mnemonic from stdin."
    ),
    passphrase_stdin: bool = typer.Option(
        False,
        "--passphrase-stdin",
        help="Read an optional BIP39 passphrase from the next stdin line.",
    ),
    password_stdin: bool = typer.Option(
        False,
        "--pq-wallet-password-stdin",
        help="Read the new PQ keyfile password and confirmation from stdin.",
    ),
    overwrite: bool = typer.Option(False, "--overwrite", help="Replace an existing PQ wallet."),
    address: Optional[str] = typer.Option(
        None,
        "--address",
        help="0x EVM H160 address for external EIP-191 signing (MetaMask, Ledger ETH, MPC).",
    ),
    prepare_message: bool = typer.Option(
        False,
        "--prepare-message",
        help="Generate/save a local PQ wallet and print the EIP-191 message to sign externally.",
    ),
    eth_signature: Optional[str] = typer.Option(
        None,
        "--eth-signature",
        help="65-byte 0x-hex EIP-191 signature from an external Ethereum signer.",
    ),
):
    """Bind an Ethereum H160 to a tagged PQ commitment; EC transactions are refused afterwards."""
    app_ctx = ctx_of(ctx)
    # Direct callers receive Typer's declaration object for omitted options.
    if not isinstance(overwrite, bool):
        overwrite = bool(overwrite.default)
    if isinstance(address, typer.models.OptionInfo):
        address = address.default
    if not isinstance(prepare_message, bool):
        prepare_message = bool(prepare_message.default)
    if isinstance(eth_signature, typer.models.OptionInfo):
        eth_signature = eth_signature.default
    if migration_type not in ("ml-dsa-65", "p384-rolling"):
        app_ctx.output.error("--type must be ml-dsa-65 or p384-rolling")
        raise typer.Exit(2)
    external_eip191 = bool(address is not None or prepare_message or eth_signature is not None)
    reject_unsupported_tx_options(app_ctx, "evm bind")
    if external_eip191:
        if private_key_stdin or mnemonic_stdin or passphrase_stdin:
            app_ctx.output.error(
                "--address / --prepare-message / --eth-signature cannot be combined with "
                "--private-key-stdin, --mnemonic-stdin, or --passphrase-stdin"
            )
            raise typer.Exit(2)
        if prepare_message and eth_signature is not None:
            app_ctx.output.error("--prepare-message and --eth-signature are mutually exclusive")
            raise typer.Exit(2)
        if not address:
            app_ctx.output.error("--address is required with --prepare-message or --eth-signature")
            raise typer.Exit(2)
        if not prepare_message and eth_signature is None:
            app_ctx.output.error(
                "pass either --prepare-message (step 1) or --eth-signature 0x... (step 2) "
                "with --address"
            )
            raise typer.Exit(2)
    if private_key_stdin and mnemonic_stdin:
        app_ctx.output.error("choose one of --private-key-stdin or --mnemonic-stdin")
        raise typer.Exit(2)
    if passphrase_stdin and private_key_stdin:
        app_ctx.output.error("--passphrase-stdin cannot be combined with --private-key-stdin")
        raise typer.Exit(2)
    if passphrase_stdin and not mnemonic_stdin:
        app_ctx.output.error("--passphrase-stdin requires --mnemonic-stdin")
        raise typer.Exit(2)
    keyfile = _keyfile(app_ctx, pq_wallet_name)
    destination = _wallet(app_ctx, pq_wallet_name)
    public_keyfile = Path(destination.coldkeypub_file.path)
    generated_mnemonic: Optional[str] = None
    try:
        if external_eip191:
            assert address is not None
            h160_hex, h160_bytes = _h160(address)
            mapped = bytes(bittensor_core.evm_mapped_account(h160_bytes))
            algorithm = "P384Rolling" if migration_type == "p384-rolling" else "MlDsa65"
            key_alg = 0 if migration_type == "p384-rolling" else 1
            dest_exists = keyfile.exists() or public_keyfile.exists()
            if prepare_message:
                if getattr(app_ctx, "dry_run", False):
                    app_ctx.output.detail(
                        "PQ EVM external binding message",
                        {
                            "dry_run": True,
                            "address": h160_hex,
                            "mapped_ss58": _mapped_ss58(mapped),
                            "pq_wallet": pq_wallet_name,
                            "scheme": migration_type,
                            "algorithm": algorithm,
                        },
                    )
                    return
                genesis = app_ctx.run(_chain_genesis)
                app_ctx.run(lambda client: _bind_precheck_for_bind(client, h160_hex, mapped))
                if dest_exists:
                    commit_bytes, pq_pub_bytes = _read_saved_evm_pq_commitment(
                        destination,
                        h160_hex=h160_hex,
                        migration_type=migration_type,
                        password=_password(app_ctx, stdin=password_stdin),
                    )
                else:
                    generated_mnemonic = bittensor_core.Keypair.generate_mnemonic(24)
                    key = bittensor_core.PqMigrationKeypair.from_mnemonic(generated_mnemonic)
                    if migration_type == "p384-rolling":
                        commit_bytes = bytes(key.p384_rolling_keypair(0).commitment)
                        pq_pub_bytes = None
                    else:
                        pq_pub_bytes = bytes(key.public_key)
                        commit_bytes = bytes.fromhex(commitment(pq_pub_bytes, "MlDsa65"))
                    if hasattr(app_ctx.output, "mnemonic"):
                        app_ctx.output.mnemonic("PQ EVM wallet", generated_mnemonic)
                    else:
                        app_ctx.output.alert(
                            "BACK UP THIS NEW PQ WALLET MNEMONIC NOW; it is shown only once."
                        )
                        app_ctx.output.message(generated_mnemonic)
                    error_scope = (
                        app_ctx.output.with_error_data({"mnemonic": generated_mnemonic})
                        if hasattr(app_ctx.output, "with_error_data")
                        else contextlib.nullcontext()
                    )
                    with error_scope:
                        password = _password(app_ctx, stdin=password_stdin, confirm=True)
                        linked = SimpleNamespace(
                            coldkeypub=Keypair(ss58_address=_mapped_ss58(mapped))
                        )
                        save_wallet(
                            key,
                            linked,
                            destination,
                            password,
                            pq_key_type=migration_type,
                            overwrite=False,
                            extra_public_metadata={"h160": h160_hex},
                        )
                message_bytes = bytes(
                    bittensor_core.evm_commitment_bind_message(
                        genesis, h160_bytes, key_alg, commit_bytes
                    )
                )
                prep_fields: dict[str, Any] = {
                    "address": h160_hex,
                    "mapped_ss58": _mapped_ss58(mapped),
                    "pq_wallet": pq_wallet_name,
                    "scheme": migration_type,
                    "algorithm": algorithm,
                    "commitment": "0x" + commit_bytes.hex(),
                    "genesis_hash": "0x" + genesis.hex(),
                    "message": message_bytes.decode("utf-8"),
                    "message_hex": "0x" + message_bytes.hex(),
                    "next_step": (
                        f"sign this EIP-191 message with {h160_hex} (MetaMask/Ledger/wallet), "
                        f"then run: btcli evm bind --address {h160_hex} "
                        f"--pq-wallet.name {pq_wallet_name} --type {migration_type} "
                        "--eth-signature 0x<65-byte-sig>"
                    ),
                }
                if pq_pub_bytes is not None:
                    prep_fields["pq_key"] = "0x" + pq_pub_bytes.hex()
                if generated_mnemonic is not None and getattr(app_ctx.output, "json_mode", False):
                    prep_fields["mnemonic"] = generated_mnemonic
                app_ctx.output.detail("PQ EVM external binding message", prep_fields)
                if generated_mnemonic is not None and hasattr(
                    app_ctx.output, "mnemonic_clear_hint"
                ):
                    app_ctx.output.mnemonic_clear_hint()
                return

            # Step 2: submit an externally produced EIP-191 signature for the saved PQ wallet.
            assert eth_signature is not None
            eth_sig_bytes = _hex(eth_signature, "--eth-signature", 65)
            commit_bytes, pq_pub_bytes = _read_saved_evm_pq_commitment(
                destination,
                h160_hex=h160_hex,
                migration_type=migration_type,
                password=None
                if getattr(app_ctx, "dry_run", False)
                else _password(app_ctx, stdin=password_stdin),
            )
            if getattr(app_ctx, "dry_run", False):
                app_ctx.output.detail(
                    "PQ EVM binding",
                    {
                        "dry_run": True,
                        "address": h160_hex,
                        "mapped_ss58": _mapped_ss58(mapped),
                        "pq_wallet": pq_wallet_name,
                        "scheme": migration_type,
                        "algorithm": algorithm,
                        "commitment": "0x" + commit_bytes.hex(),
                    },
                )
                return
            existing = app_ctx.run(lambda client: _bind_precheck_for_bind(client, h160_hex, mapped))
            repairing_one_sided = False
            if existing is not None:
                expected_record = {"alg": algorithm, "hash": "0x" + commit_bytes.hex()}

                def _matches_commit(rec: Any) -> bool:
                    if not isinstance(rec, dict):
                        return False
                    rec_alg = rec.get("alg")
                    if isinstance(rec_alg, dict):
                        rec_alg = next(iter(rec_alg), None)
                    raw_hash = rec.get("hash")
                    rec_hash = (
                        "0x" + bytes.fromhex(raw_hash.removeprefix("0x")).hex()
                        if isinstance(raw_hash, str)
                        else ("0x" + bytes(raw_hash).hex() if raw_hash is not None else None)
                    )
                    return (
                        rec_alg
                        in (
                            algorithm,
                            algorithm[0].lower() + algorithm[1:],
                        )
                        and rec_hash == expected_record["hash"]
                    )

                if existing.get("one_sided"):
                    h160_present = (
                        existing["bound"] is not None or existing["committed"] is not None
                    )
                    mapped_present = (
                        existing["mapped_bound"] is not None
                        or existing["mapped_committed"] is not None
                    )
                    if h160_present and mapped_present:
                        matches_existing = (
                            existing["bound"] is None
                            and existing["mapped_bound"] is None
                            and _matches_commit(existing["committed"])
                            and _matches_commit(existing["mapped_committed"])
                        )
                    else:
                        present_bound = (
                            existing["bound"] if h160_present else existing["mapped_bound"]
                        )
                        present_committed = (
                            existing["committed"] if h160_present else existing["mapped_committed"]
                        )
                        matches_existing = present_bound is None and _matches_commit(
                            present_committed
                        )
                    if not matches_existing:
                        raise ValueError(
                            "existing incomplete on-chain binding does not match this PQ wallet's "
                            "commitment"
                        )
                    repairing_one_sided = True
                else:
                    if not (
                        _matches_commit(existing["committed"])
                        and _matches_commit(existing["mapped_committed"])
                    ):
                        raise ValueError(
                            "on-chain PQ key or commitment does not match this PQ wallet"
                        )
                    app_ctx.output.detail(
                        "PQ EVM binding",
                        {
                            "address": h160_hex,
                            "algorithm": algorithm,
                            "commitment": "0x" + commit_bytes.hex(),
                            "verified": True,
                            "already_bound": True,
                            "wallet_saved": False,
                            "pq_wallet": pq_wallet_name,
                        },
                    )
                    return

            app_ctx.output.alert(
                "After binding, ordinary Ethereum ECDSA transactions from this H160 will be "
                "refused."
            )
            app_ctx.confirm(f"Permanently bind {h160_hex} to {migration_type}?")
            derived = {
                "h160": h160_bytes,
                "mapped_account": mapped,
                "migration_type": migration_type,
                "commitment_hash": commit_bytes,
                "pq_public": pq_pub_bytes,
                "eth_signature": eth_sig_bytes,
            }
            submit_bind = (
                (lambda client: _bind_chain(client, app_ctx, derived, allow_one_sided=True))
                if repairing_one_sided
                else (lambda client: _bind_chain(client, app_ctx, derived))
            )
            fields = app_ctx.run(submit_bind)
            app_ctx.output.detail("PQ EVM binding", fields)
            return

        derivation_path = _path(index, path)
        dest_exists = keyfile.exists() or public_keyfile.exists()
        if private_key_stdin and dest_exists:
            app_ctx.output.error(
                "refusing to overwrite an existing PQ wallet with --private-key-stdin",
                note=(
                    "each --private-key-stdin bind generates a fresh random PQ mnemonic; "
                    "overwriting an existing wallet would destroy a previously saved key "
                    "if an earlier bind transaction lands on-chain"
                ),
                help="check `btcli evm pq-status` first, or choose a distinct --pq-wallet.name",
            )
            raise typer.Exit(2)
        if not overwrite and dest_exists:
            raise ValueError(f"PQ wallet already exists: {keyfile}")
        if getattr(app_ctx, "dry_run", False):
            app_ctx.output.detail(
                "PQ EVM binding",
                {
                    "dry_run": True,
                    "pq_wallet": pq_wallet_name,
                    "scheme": migration_type,
                    "derivation_path": derivation_path,
                },
            )
            return
        genesis = app_ctx.run(_chain_genesis)
        if private_key_stdin:
            private = _hex(_secret(True, "secp256k1 private key"), "private key", 32)
            eth_private_key = private
            generated_mnemonic = bittensor_core.Keypair.generate_mnemonic(24)
            key = bittensor_core.PqMigrationKeypair.from_mnemonic(generated_mnemonic)
            derived = bittensor_core.evm_bind_from_private_key(private, key, genesis)
            derived["direct_eth_signature"] = bytes(derived["eth_signature"])
            if migration_type == "p384-rolling":
                derived["pq_public"] = bytes(key.p384_rolling_keypair(0).public_key)
            derived["eth_signature"] = bytes(
                bittensor_core.evm_commitment_signature_from_private_key(
                    eth_private_key,
                    genesis,
                    bytes(derived["h160"]),
                    bytes(derived["pq_public"]),
                    0 if migration_type == "p384-rolling" else 1,
                )
            )
        else:
            mnemonic = _secret(mnemonic_stdin, "BIP39 mnemonic")
            passphrase = (
                _secret(passphrase_stdin, "BIP39 passphrase", allow_empty=True)
                if passphrase_stdin
                else None
            )
            key = bittensor_core.evm_pq_key_from_mnemonic(mnemonic, derivation_path, passphrase)
            derived = bittensor_core.evm_bind_from_mnemonic(
                mnemonic, genesis, derivation_path, passphrase
            )
            derived["direct_eth_signature"] = bytes(derived["eth_signature"])
            if migration_type == "p384-rolling":
                derived["pq_public"] = bytes(key.p384_rolling_keypair(0).public_key)
            eth_private_key = bytes(
                bittensor_core.evm_private_key_from_mnemonic(mnemonic, derivation_path, passphrase)
            )
            derived["eth_signature"] = bytes(
                bittensor_core.evm_commitment_signature_from_private_key(
                    eth_private_key,
                    genesis,
                    bytes(derived["h160"]),
                    bytes(derived["pq_public"]),
                    0 if migration_type == "p384-rolling" else 1,
                )
            )
        derived["migration_type"] = migration_type
        h160_hex = "0x" + derived["h160"].hex()
        existing = app_ctx.run(
            lambda client: _bind_precheck_for_bind(client, h160_hex, derived["mapped_account"])
        )
        repairing_one_sided = False
        if existing is not None:
            algorithm = "P384Rolling" if migration_type == "p384-rolling" else "MlDsa65"
            expected_hash = bytes.fromhex(commitment(derived["pq_public"], algorithm))
            if existing.get("one_sided"):
                # Pre-existing one-sided H160/native record or missing commitment links (#37):
                # allow ordinary `btcli evm bind` to complete the missing mirror/links using the
                # exact matching (and possibly rotated) on-chain commitment.
                h160_present = existing["bound"] is not None or existing["committed"] is not None
                mapped_present = (
                    existing["mapped_bound"] is not None or existing["mapped_committed"] is not None
                )
                if h160_present and mapped_present:
                    h160_match, h160_index = match_existing_binding(
                        existing["bound"],
                        existing["committed"],
                        key=key,
                        migration_type=migration_type,
                        public_key=derived["pq_public"],
                        commitment_hash=expected_hash,
                        algorithm=algorithm,
                    )
                    mapped_match, mapped_index = match_existing_binding(
                        existing["mapped_bound"],
                        existing["mapped_committed"],
                        key=key,
                        migration_type=migration_type,
                        public_key=derived["pq_public"],
                        commitment_hash=expected_hash,
                        algorithm=algorithm,
                    )
                    same_kind = (
                        existing["bound"] is not None and existing["mapped_bound"] is not None
                    ) or (
                        existing["committed"] is not None
                        and existing["mapped_committed"] is not None
                    )
                    matched = (
                        same_kind and h160_match and mapped_match and h160_index == mapped_index
                    )
                    matched_index = h160_index
                    present_bound = existing["bound"] or existing["mapped_bound"]
                else:
                    present_bound = existing["bound"] if h160_present else existing["mapped_bound"]
                    present_committed = (
                        existing["committed"] if h160_present else existing["mapped_committed"]
                    )
                    matched, matched_index = match_existing_binding(
                        present_bound,
                        present_committed,
                        key=key,
                        migration_type=migration_type,
                        public_key=derived["pq_public"],
                        commitment_hash=expected_hash,
                        algorithm=algorithm,
                    )
                if not matched:
                    raise ValueError("on-chain PQ key or commitment does not match the derived key")
                if present_bound is not None:
                    if migration_type != "ml-dsa-65":
                        raise ValueError(
                            "existing one-sided direct PQ binding requires --type ml-dsa-65 "
                            "to complete"
                        )
                    derived["migration_type"] = None
                    derived["eth_signature"] = derived["direct_eth_signature"]
                elif (
                    migration_type == "p384-rolling"
                    and matched_index is not None
                    and matched_index != 0
                ):
                    rotated = key.p384_rolling_keypair(matched_index)
                    derived["pq_public"] = bytes(rotated.public_key)
                    derived["commitment_hash"] = bytes(rotated.commitment)
                    derived["eth_signature"] = bytes(
                        bittensor_core.evm_commitment_signature_from_private_key(
                            eth_private_key,
                            genesis,
                            bytes(derived["h160"]),
                            derived["pq_public"],
                            0,
                        )
                    )
                repairing_one_sided = True
            else:
                h160_match, h160_index = match_existing_binding(
                    existing["bound"],
                    existing["committed"],
                    key=key,
                    migration_type=migration_type,
                    public_key=derived["pq_public"],
                    commitment_hash=expected_hash,
                    algorithm=algorithm,
                )
                mapped_match, mapped_index = match_existing_binding(
                    existing["mapped_bound"],
                    existing["mapped_committed"],
                    key=key,
                    migration_type=migration_type,
                    public_key=derived["pq_public"],
                    commitment_hash=expected_hash,
                    algorithm=algorithm,
                )
                if not (h160_match and mapped_match and h160_index == mapped_index):
                    raise ValueError("on-chain PQ key or commitment does not match the derived key")
                wallet_saved = False
                if not dest_exists or overwrite:
                    password = _password(app_ctx, stdin=password_stdin, confirm=True)
                    linked = SimpleNamespace(
                        coldkeypub=Keypair(ss58_address=_mapped_ss58(derived["mapped_account"]))
                    )
                    save_wallet(
                        key,
                        linked,
                        destination,
                        password,
                        pq_key_type=migration_type,
                        overwrite=overwrite,
                        extra_public_metadata={"h160": h160_hex},
                    )
                    wallet_saved = True
                already_fields: dict[str, Any] = {
                    "address": h160_hex,
                    "algorithm": algorithm,
                    "verified": True,
                    "already_bound": True,
                    "wallet_saved": wallet_saved,
                    "pq_wallet": pq_wallet_name,
                }
                if h160_index is not None:
                    already_fields["rolling_index"] = h160_index
                app_ctx.output.detail("PQ EVM binding", already_fields)
                return

        app_ctx.output.alert(
            "After binding, ordinary Ethereum ECDSA transactions from this H160 will be refused."
        )
        app_ctx.confirm(f"Permanently bind {h160_hex} to {migration_type}?")

        if generated_mnemonic is not None:
            # Reveal the phrase before any fallible persistence or submission.
            # Otherwise a filesystem or chain error can hide its only recovery path.
            if hasattr(app_ctx.output, "mnemonic"):
                app_ctx.output.mnemonic("PQ EVM wallet", generated_mnemonic)
            else:
                app_ctx.output.alert(
                    "BACK UP THIS NEW PQ WALLET MNEMONIC NOW; it is shown only once."
                )
                app_ctx.output.message(generated_mnemonic)
        error_scope = (
            app_ctx.output.with_error_data({"mnemonic": generated_mnemonic})
            if generated_mnemonic is not None and hasattr(app_ctx.output, "with_error_data")
            else contextlib.nullcontext()
        )
        with error_scope:
            try:
                password = _password(app_ctx, stdin=password_stdin, confirm=True)
                linked = SimpleNamespace(
                    coldkeypub=Keypair(ss58_address=_mapped_ss58(derived["mapped_account"]))
                )
                submit_bind = (
                    (lambda client: _bind_chain(client, app_ctx, derived, allow_one_sided=True))
                    if repairing_one_sided
                    else (lambda client: _bind_chain(client, app_ctx, derived))
                )
                if not dest_exists:
                    # New destination: persist before submission so a timeout after inclusion
                    # never strands a freshly created wallet.
                    save_wallet(
                        key,
                        linked,
                        destination,
                        password,
                        pq_key_type=migration_type,
                        overwrite=False,
                        extra_public_metadata={"h160": h160_hex},
                    )
                    fields = app_ctx.run(submit_bind)
                else:
                    # Existing destination with --overwrite (deterministic mnemonic mode only):
                    # submit first so a failed bind never destroys the existing wallet (#26).
                    fields = app_ctx.run(submit_bind)
                    save_wallet(
                        key,
                        linked,
                        destination,
                        password,
                        pq_key_type=migration_type,
                        overwrite=True,
                        extra_public_metadata={"h160": h160_hex},
                    )
            except typer.Exit:
                if (
                    generated_mnemonic is not None
                    and getattr(app_ctx.output, "json_mode", False)
                    and not getattr(app_ctx.output, "_extra_error_emitted", False)
                ):
                    app_ctx.output.error(
                        "EVM PQ binding aborted after generating a PQ recovery phrase",
                        data={"mnemonic": generated_mnemonic},
                    )
                raise
        if generated_mnemonic is not None and getattr(app_ctx.output, "json_mode", False):
            fields = {**fields, "mnemonic": generated_mnemonic}
        app_ctx.output.detail("PQ EVM binding", fields)
        if generated_mnemonic is not None and hasattr(app_ctx.output, "mnemonic_clear_hint"):
            app_ctx.output.mnemonic_clear_hint()
    except typer.Exit:
        raise
    except Exception as error:
        if generated_mnemonic is not None and getattr(app_ctx.output, "json_mode", False):
            app_ctx.output.error(str(error), data={"mnemonic": generated_mnemonic})
        else:
            app_ctx.output.error(str(error))
        raise typer.Exit(1) from error


def _public_pq_evm_wallet(app_ctx: Any, name: str) -> tuple[Any, bytes, str]:
    wallet = _wallet(app_ctx, name)
    if not _keyfile(app_ctx, name).is_file():
        raise ValueError(f"PQ wallet not found: {wallet.coldkey_file.path}")
    try:
        h160 = json.loads(Path(wallet.coldkeypub_file.path).read_text())["h160"]
    except (KeyError, OSError) as error:
        raise ValueError(
            "PQ wallet H160 link is missing; re-run `btcli evm bind` or `btcli wallet recover-pq`"
        ) from error
    h160, address = _h160(h160)
    legacy_mapped = bytes(bittensor_core.evm_mapped_account(address))
    account_bytes = bytes.fromhex(ss58_decode(wallet.coldkeypub.ss58_address))
    if account_bytes != legacy_mapped and account_bytes[:20] != address:
        raise ValueError("PQ wallet account does not match its H160 link")
    return wallet, account_bytes, h160


def _review_and_confirm_pq_evm_call(
    app_ctx: Any,
    *,
    name: str,
    target: bytes,
    data: bytes,
    value_wei: int,
    gas_limit: int,
    max_fee: int,
    summary: str,
) -> Optional[dict[str, Any]]:
    """Validate inputs, show review summary, honor --dry-run, and confirm BEFORE unlocking."""
    reject_unsupported_tx_options(app_ctx, summary, allow_mev_shield=True)
    _u256_limbs(value_wei, "value")
    _u256_limbs(max_fee, "max_fee_per_gas")
    _validate_gas_limit(gas_limit)
    _, mapped, h160 = _public_pq_evm_wallet(app_ctx, name)
    mapped_ss58 = _mapped_ss58(mapped)
    target_hex = "0x" + target.hex()
    data_hex = "0x" + data.hex()
    data_display = data_hex if len(data_hex) <= 74 else f"{data_hex[:70]}... ({len(data)} bytes)"
    stages = [
        (
            "PQ EVM",
            [
                ("source", h160),
                ("mapped account", mapped_ss58),
                ("target", target_hex),
                ("value (wei)", str(value_wei)),
            ],
        ),
        (
            "Gas",
            [
                ("gas limit", str(gas_limit)),
                ("max fee per gas", str(max_fee)),
            ],
        ),
        (
            "Transaction",
            [
                ("operation", summary),
                ("pq wallet", name),
                ("calldata", data_display, "dim"),
            ],
        ),
    ]
    if getattr(app_ctx, "dry_run", False):
        if hasattr(app_ctx, "output") and hasattr(app_ctx.output, "transaction_card"):
            app_ctx.output.transaction_card(stages)
        return {
            "dry_run": True,
            "source": h160,
            "mapped_ss58": mapped_ss58,
            "target": target_hex,
            "value_wei": value_wei,
            "gas_limit": gas_limit,
            "max_fee_per_gas": max_fee,
            "calldata_bytes": len(data),
        }
    if hasattr(app_ctx, "show_review"):
        app_ctx.show_review(
            stages,
            question=f"{summary} to {target_hex}",
            confirm_facts=[("signing as", h160), ("mapped account", mapped_ss58)],
        )
    elif hasattr(app_ctx, "confirm"):
        app_ctx.confirm(f"{summary} from {h160} to {target_hex}?")
    return None


async def _authorized_wallet(client: Any, app_ctx: Any, name: str, password_stdin: bool):
    wallet, mapped, h160 = _public_pq_evm_wallet(app_ctx, name)
    mapped_ss58 = _mapped_ss58(mapped)
    legacy_mapped = bytes(bittensor_core.evm_mapped_account(bytes.fromhex(h160[2:])))
    if mapped != legacy_mapped:
        alias_owner = await client.query(("HashedAccounts", "EvmAliases"), [h160])
        if normalize_account_value(alias_owner) != normalize_account_value(mapped_ss58):
            raise ValueError(
                "on-chain HashedAccounts.EvmAliases owner does not match this PQ wallet"
            )
    if not is_pq_wallet(wallet) and is_hashed_account_key(wallet.coldkeypub):
        bound_h160 = await client.query(("PqKeys", "PqKeyOfH160"), [h160])
        bound_native = await client.query(("PqKeys", "PqKeyOf"), [mapped_ss58])
        if bound_h160 is not None or bound_native is not None:
            raise ValueError(
                "this H160 has been superseded by a PQ key binding; use the bound PQ wallet"
            )
        migrated_h160 = await client.query(("PqKeys", "MigratedH160"), [h160])
        migrated_native = await client.query(("PqKeys", "MigratedAccounts"), [mapped_ss58])
        hashed_account = await client.query(("HashedAccounts", "Accounts"), [mapped_ss58])
        if migrated_h160 is None or migrated_native is None or not isinstance(hashed_account, dict):
            raise ValueError(
                "this H160 is not migrated to a HashedAccounts V1 rotating wallet on chain"
            )
        if normalize_account_value(migrated_h160) != normalize_account_value(mapped_ss58):
            raise ValueError("on-chain MigratedH160 account does not match this wallet")
        on_chain_desc = encode_rotating_descriptor(hashed_account.get("descriptor"))
        if on_chain_desc != bytes(wallet.coldkeypub.hashed_descriptor):
            raise ValueError("on-chain V1 rotating descriptor does not match this wallet")
        signer = WalletSigner(wallet, "coldkey", password=_password(app_ctx, stdin=password_stdin))
        return signer, mapped, h160
    signer = _signer(wallet, _password(app_ctx, stdin=password_stdin))
    binding = await client.query(("PqKeys", "PqCommitmentOfH160"), [h160])
    if isinstance(binding, dict):
        mirrored = await client.query(("PqKeys", "PqCommitmentOf"), [mapped_ss58])
        if binding != mirrored:
            raise ValueError("on-chain native PQ commitment mirror does not match this H160")
        link_account = await client.query(("PqKeys", "PqCommitmentAccountOfH160"), [h160])
        if normalize_account_value(link_account) != normalize_account_value(mapped_ss58):
            raise ValueError(
                "on-chain H160 commitment account link is missing; "
                "complete the binding with `btcli evm bind` or `btcli evm migrate`"
            )
        link_h160 = await client.query(("PqKeys", "PqCommitmentH160OfAccount"), [mapped_ss58])
        if not h160_commitment_links_match(link_account, link_h160, mapped_ss58, h160):
            raise ValueError(
                "on-chain H160 commitment reverse link is missing or inconsistent; "
                "complete the binding with `btcli evm bind` or `btcli evm migrate`"
            )
        substrate = client._substrate.raw if hasattr(client, "_substrate") else client
        await verify_pq_binding(substrate, signer)
        return signer, mapped, h160
    binding = await client.query(("PqKeys", "PqKeyOfH160"), [h160])
    mirrored = await client.query(("PqKeys", "PqKeyOf"), [mapped_ss58])
    if pq_public(mirrored) != pq_public(binding):
        raise ValueError("on-chain native PQ mirror does not match this H160")
    if (signer.is_p384_rolling or getattr(signer, "_supports_p384_rolling", False)) and isinstance(
        binding, dict
    ):
        scheme = binding.get("scheme")
        if isinstance(scheme, dict):
            scheme = next(iter(scheme), None)
        if scheme in ("MlDsa65", "mlDsa65"):
            mldsa_public = bytes(signer._unlock().public_key)
            if pq_public(binding) != mldsa_public:
                raise ValueError("on-chain PQ binding does not match this wallet")
            signer.scheme = "ml-dsa-65"
            signer.is_p384_rolling = False
            signer.is_pq_commitment_reveal = False
            signer.crypto_type = 3
            return signer, mapped, h160
    if pq_public(binding) != signer.pq_public_key:
        raise ValueError("on-chain PQ binding does not match this wallet")
    return signer, mapped, h160


async def _pq_evm_call(
    client: Any,
    app_ctx: Any,
    name: str,
    target: bytes,
    data: bytes,
    value_wei: int,
    gas_limit: int,
    max_fee: int,
    password_stdin: bool,
    *,
    _reviewed: bool = False,
    summary: str = "PQ EVM call",
):
    value_limbs = _u256_limbs(value_wei, "value")
    max_fee_limbs = _u256_limbs(max_fee, "max_fee_per_gas")
    validated_gas_limit = _validate_gas_limit(gas_limit)
    if not _reviewed and (
        getattr(app_ctx, "dry_run", False)
        or hasattr(app_ctx, "show_review")
        or hasattr(app_ctx, "confirm")
    ):
        preview = _review_and_confirm_pq_evm_call(
            app_ctx,
            name=name,
            target=target,
            data=data,
            value_wei=value_wei,
            gas_limit=validated_gas_limit,
            max_fee=max_fee,
            summary=summary,
        )
        if preview is not None:
            return preview
    signer, _, h160 = await _authorized_wallet(client, app_ctx, name, password_stdin)
    call = await client._substrate.raw.compose_call(
        "PqKeys",
        "evm_call",
        {
            "source": bytes.fromhex(h160[2:]),
            "target": target,
            "input": data,
            # primitive_types::U256 SCALE-encodes as four little-endian u64 limbs.
            "value": value_limbs,
            "gas_limit": validated_gas_limit,
            "max_fee_per_gas": max_fee_limbs,
            "max_priority_fee_per_gas": None,
            "access_list": [],
        },
    )
    shielded = (
        app_ctx.resolve_mev_shield(default=False)[0]
        if hasattr(app_ctx, "resolve_mev_shield")
        else bool(getattr(app_ctx, "mev_shield", False))
    )
    if shielded:
        result = await submit_pq_call(client, call, signer, shielded=True)
    else:
        result = await submit_pq_call(client, call, signer)
    if not result.success:
        detail = result.message or (
            str(result.error) if getattr(result, "error", None) is not None else "unknown error"
        )
        if getattr(result, "data", None) and result.data.get("submission_outcome_unknown"):
            raise ValueError(
                f"PQ EVM call submission outcome unknown: {detail} "
                "(verify on-chain state before retrying)"
            )
        raise ValueError(f"PQ EVM call failed: {detail}")
    if not evm_execution_succeeded(result):
        reason = _evm_failure_reason(result)
        if reason:
            raise ValueError(f"EVM execution failed: {reason}")
        raise ValueError("EVM execution reverted or its execution event is missing")
    # Frontier increments the mapped account's EVM nonce in addition to the
    # signed extrinsic nonce. The transport's inclusion hook only retires the
    # latter; re-read account_nextIndex before a subsequent PQ EVM call.
    client._substrate.raw.clear_nonce_cache_for_account(signer.ss58_address)
    return {
        "source": h160,
        "target": "0x" + target.hex(),
        "block_hash": result.block_hash,
        "success": True,
    }


@with_tx_globals
def transfer(
    ctx: typer.Context,
    pq_wallet_name: str = typer.Option("pq_evm", "--pq-wallet.name"),
    dest: str = typer.Option(..., "--dest", help="Destination H160 or SS58."),
    amount: str = typer.Option(..., "--amount", help="Amount in TAO."),
    gas_limit: int = typer.Option(100_000, "--gas-limit", min=21_000),
    max_fee: int = typer.Option(
        10_000_000_000, "--max-fee-per-gas", min=0, help="Maximum fee in wei per gas."
    ),
    password_stdin: bool = typer.Option(
        False, "--pq-wallet-password-stdin", help="Read the PQ keyfile password from stdin."
    ),
):
    """Transfer TAO from a bound H160 to an H160 or an SS58 balance account."""
    app_ctx = ctx_of(ctx)
    try:
        value = balance_to_wei(Balance.from_tao(amount))
        dest_text = dest.strip()
        if dest_text.startswith(("0x", "0X")) or is_h160("0x" + dest_text):
            target = bytes.fromhex(normalize_h160(dest_text)[2:])
            data = b""
        else:
            precompile = evm_precompiles.get_precompile("balance-transfer")
            target = bytes.fromhex(precompile.address.removeprefix("0x"))
            encoded = evm_precompiles.encode_call(precompile.function("transfer"), [dest_text])
            data = bytes.fromhex(encoded.removeprefix("0x"))
        preview = _review_and_confirm_pq_evm_call(
            app_ctx,
            name=pq_wallet_name,
            target=target,
            data=data,
            value_wei=value,
            gas_limit=gas_limit,
            max_fee=max_fee,
            summary=f"PQ EVM transfer ({amount} TAO)",
        )
        if preview is not None:
            app_ctx.output.detail("PQ EVM transfer", preview)
            return
        result = app_ctx.run(
            lambda client: _pq_evm_call(
                client,
                app_ctx,
                pq_wallet_name,
                target,
                data,
                value,
                gas_limit,
                max_fee,
                password_stdin,
                _reviewed=True,
                summary=f"PQ EVM transfer ({amount} TAO)",
            )
        )
        app_ctx.output.detail("PQ EVM transfer", result)
    except (ValueError, OSError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1) from error


@with_tx_globals
def pq_call(
    ctx: typer.Context,
    pq_wallet_name: str = typer.Option("pq_evm", "--pq-wallet.name"),
    target: str = typer.Option(..., "--target"),
    data: str = typer.Option("0x", "--data"),
    value: str = typer.Option("0", "--value", help="TAO value."),
    gas_limit: int = typer.Option(100_000, "--gas-limit", min=21_000),
    max_fee: int = typer.Option(
        10_000_000_000, "--max-fee-per-gas", min=0, help="Maximum fee in wei per gas."
    ),
    password_stdin: bool = typer.Option(
        False, "--pq-wallet-password-stdin", help="Read the PQ keyfile password from stdin."
    ),
):
    """Execute an EVM call with the bound H160 as msg.sender and a PQ outer signature."""
    app_ctx = ctx_of(ctx)
    try:
        _, address = _h160(target)
        calldata = _hex(data, "data")
        value_wei = balance_to_wei(Balance.from_tao(value))
        preview = _review_and_confirm_pq_evm_call(
            app_ctx,
            name=pq_wallet_name,
            target=address,
            data=calldata,
            value_wei=value_wei,
            gas_limit=gas_limit,
            max_fee=max_fee,
            summary="PQ EVM call",
        )
        if preview is not None:
            app_ctx.output.detail("PQ EVM call", preview)
            return
        result = app_ctx.run(
            lambda client: _pq_evm_call(
                client,
                app_ctx,
                pq_wallet_name,
                address,
                calldata,
                value_wei,
                gas_limit,
                max_fee,
                password_stdin,
                _reviewed=True,
                summary="PQ EVM call",
            )
        )
        app_ctx.output.detail("PQ EVM call", result)
    except (ValueError, OSError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1) from error


@with_globals
def pq_status(ctx: typer.Context, address: str = typer.Option(..., "--address")):
    """Read the immutable PQ H160 binding and its mirrored native binding."""
    h160_status(ctx_of(ctx), address)
