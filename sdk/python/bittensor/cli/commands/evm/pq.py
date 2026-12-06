"""Post-quantum H160 binding and authorization commands.

H160-specific derivation stays here; encrypted wallets and full-payload signing
reuse the shared PQ migration wallet and signer.
"""

from __future__ import annotations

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
from ....evm.addresses import normalize_h160, resolve_evm_recipient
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
    save_wallet,
)
from ....pq_migration import (
    verify_binding as verify_pq_binding,
)
from ....seed_migration import binding_matches, h160_status
from ....sp_core import Keypair
from ...context import ctx_of
from ...globals import with_globals, with_tx_globals
from ...prompt import interactive
from ._shared import PANEL_KEYS, PANEL_MONEY

_HEX = set("0123456789abcdefABCDEF")


def register(app: typer.Typer) -> None:
    app.command("bind", rich_help_panel=PANEL_KEYS)(bind)
    app.command("transfer", rich_help_panel=PANEL_MONEY)(transfer)


def _secret(stdin: bool, prompt: str) -> str:
    if stdin:
        return sys.stdin.readline().rstrip("\r\n")
    if not sys.stdin.isatty():
        raise typer.BadParameter("secret input requires a terminal or its --*-stdin flag")
    return typer.prompt(prompt, hide_input=True)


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
    return typer.prompt("PQ keyfile password", hide_input=True, confirmation_prompt=confirm)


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


async def _bind_precheck(client: Any, h160: str, mapped: bytes) -> Optional[dict[str, Any]]:
    if await client.query(("PqKeys", "EcFrozen")):
        raise ValueError("PQ H160 binding is frozen")
    bound = await client.query(("PqKeys", "PqKeyOfH160"), [h160])
    committed = await client.query(("PqKeys", "PqCommitmentOfH160"), [h160])
    mapped_ss58 = _mapped_ss58(mapped)
    mapped_bound = await client.query(("PqKeys", "PqKeyOf"), [mapped_ss58])
    mapped_committed = await client.query(("PqKeys", "PqCommitmentOf"), [mapped_ss58])
    existing = bound is not None or committed is not None
    if existing != (mapped_bound is not None or mapped_committed is not None):
        raise ValueError("the H160 and mapped-account PQ bindings are inconsistent")
    if not existing:
        recipient = await resolve_evm_recipient(client._substrate, h160)
        if bytes.fromhex(ss58_decode(recipient.account)) != mapped:
            raise ValueError("an existing hashed alias makes this H160 ineligible for binding")
        return None
    return {
        "bound": bound,
        "committed": committed,
        "mapped_bound": mapped_bound,
        "mapped_committed": mapped_committed,
    }


async def _bind_chain(client: Any, app_ctx: Any, derivation: dict[str, bytes]):
    h160 = "0x" + derivation["h160"].hex()
    await _bind_precheck(client, h160, derivation["mapped_account"])
    if app_ctx.dry_run:
        return {"dry_run": True, "address": h160}
    migration_type = derivation["migration_type"]
    committed = migration_type is not None
    if committed:
        algorithm = "P384Rolling" if migration_type == "p384-rolling" else "MlDsa65"
        binding_commitment = {
            "alg": algorithm,
            "hash": bytes.fromhex(commitment(derivation["pq_public"], algorithm)),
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
    h160_record = await client.query(("PqKeys", storage), [h160])
    mapped_record = await client.query(
        ("PqKeys", native_storage), [_mapped_ss58(derivation["mapped_account"])]
    )
    if committed:
        expected = {
            "alg": binding_commitment["alg"],
            "hash": "0x" + binding_commitment["hash"].hex(),
        }
        valid = h160_record == mapped_record == expected
    else:
        expected = derivation["pq_public"]
        valid = pq_public(h160_record) == expected and pq_public(mapped_record) == expected
    if not valid:
        raise ValueError("on-chain PQ binding verification failed")
    return {
        "address": h160,
        "mapped_ss58": ss58_encode(derivation["mapped_account"]),
        "algorithm": binding_commitment["alg"] if committed else "MlDsa65",
        "commitment": "0x" + binding_commitment["hash"].hex() if committed else None,
        "pq_key": "0x" + derivation["pq_public"].hex(),
        "block_hash": result.block_hash,
        "verified": True,
    }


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
):
    """Bind an Ethereum H160 to a tagged PQ commitment; EC transactions are refused afterwards."""
    app_ctx = ctx_of(ctx)
    # Direct callers receive Typer's declaration object for omitted options.
    if not isinstance(overwrite, bool):
        overwrite = bool(overwrite.default)
    if migration_type not in ("ml-dsa-65", "p384-rolling"):
        app_ctx.output.error("--type must be ml-dsa-65 or p384-rolling")
        raise typer.Exit(2)
    if private_key_stdin and mnemonic_stdin:
        app_ctx.output.error("choose one of --private-key-stdin or --mnemonic-stdin")
        raise typer.Exit(2)
    keyfile = _keyfile(app_ctx, pq_wallet_name)
    destination = _wallet(app_ctx, pq_wallet_name)
    public_keyfile = Path(destination.coldkeypub_file.path)
    generated_mnemonic: Optional[str] = None
    try:
        derivation_path = _path(index, path)
        if not overwrite and (keyfile.exists() or public_keyfile.exists()):
            raise ValueError(f"PQ wallet already exists: {keyfile}")
        genesis = app_ctx.run(_chain_genesis)
        if private_key_stdin:
            private = _hex(_secret(True, "secp256k1 private key"), "private key", 32)
            generated_mnemonic = bittensor_core.Keypair.generate_mnemonic(24)
            key = bittensor_core.PqMigrationKeypair.from_mnemonic(generated_mnemonic)
            derived = bittensor_core.evm_bind_from_private_key(private, key, genesis)
            if migration_type == "p384-rolling":
                derived["pq_public"] = bytes(
                    bittensor_core.P384RollingKeypair.from_mini_secret(
                        bytes(key.pq_seed_bytes), 0
                    ).public_key
                )
            derived["eth_signature"] = bytes(
                bittensor_core.evm_commitment_signature_from_private_key(
                    private,
                    genesis,
                    bytes(derived["h160"]),
                    bytes(derived["pq_public"]),
                    0 if migration_type == "p384-rolling" else 1,
                )
            )
        else:
            mnemonic = _secret(mnemonic_stdin, "BIP39 mnemonic")
            passphrase = _secret(passphrase_stdin, "BIP39 passphrase") if passphrase_stdin else None
            key = bittensor_core.evm_pq_key_from_mnemonic(mnemonic, derivation_path, passphrase)
            derived = bittensor_core.evm_bind_from_mnemonic(
                mnemonic, genesis, derivation_path, passphrase
            )
            if migration_type == "p384-rolling":
                derived["pq_public"] = bytes(
                    bittensor_core.P384RollingKeypair.from_mini_secret(
                        bytes(key.pq_seed_bytes), 0
                    ).public_key
                )
            derived["eth_signature"] = bytes(
                bittensor_core.evm_commitment_signature_from_private_key(
                    bittensor_core.evm_private_key_from_mnemonic(
                        mnemonic, derivation_path, passphrase
                    ),
                    genesis,
                    bytes(derived["h160"]),
                    bytes(derived["pq_public"]),
                    0 if migration_type == "p384-rolling" else 1,
                )
            )
        derived["migration_type"] = migration_type
        existing = app_ctx.run(
            lambda client: _bind_precheck(
                client, "0x" + derived["h160"].hex(), derived["mapped_account"]
            )
        )
        if existing is not None:
            algorithm = "P384Rolling" if migration_type == "p384-rolling" else "MlDsa65"
            expected = {
                "alg": algorithm,
                "hash": bytes.fromhex(commitment(derived["pq_public"], algorithm)),
            }
            matches = binding_matches(
                existing["bound"],
                existing["committed"],
                derived["pq_public"],
                expected["hash"],
                algorithm,
            ) and binding_matches(
                existing["mapped_bound"],
                existing["mapped_committed"],
                derived["pq_public"],
                expected["hash"],
                algorithm,
            )
            if not matches:
                raise ValueError("on-chain PQ key or commitment does not match the derived key")
            app_ctx.output.detail(
                "PQ EVM binding",
                {
                    "address": "0x" + derived["h160"].hex(),
                    "algorithm": algorithm,
                    "verified": True,
                    "already_bound": True,
                },
            )
            return
        app_ctx.output.alert(
            "After binding, ordinary Ethereum ECDSA transactions from this H160 will be refused."
        )
        app_ctx.confirm(f"Permanently bind {'0x' + derived['h160'].hex()} to {migration_type}?")
        if app_ctx.dry_run:
            app_ctx.output.detail(
                "PQ EVM binding", {"dry_run": True, "address": "0x" + derived["h160"].hex()}
            )
            return

        if generated_mnemonic is not None:
            # Reveal the phrase before any fallible persistence or submission.
            # Otherwise a filesystem or chain error can hide its only recovery path.
            app_ctx.output.alert("BACK UP THIS NEW PQ WALLET MNEMONIC NOW; it is shown only once.")
            app_ctx.output.message(generated_mnemonic)
            app_ctx.output.alert("Without this phrase the PQ wallet cannot be recovered.")
        password = _password(app_ctx, stdin=password_stdin, confirm=True)
        try:
            linked = SimpleNamespace(
                coldkeypub=Keypair(ss58_address=_mapped_ss58(derived["mapped_account"]))
            )
            save_wallet(
                key, linked, destination, password, pq_key_type=migration_type, overwrite=overwrite
            )
            metadata = json.loads(public_keyfile.read_text())
            metadata["h160"] = "0x" + derived["h160"].hex()
            from ....keyfiles import Keyfile

            Keyfile(str(public_keyfile))._write_data(json.dumps(metadata).encode(), overwrite=True)
        except BaseException:
            keyfile.unlink(missing_ok=True)
            public_keyfile.unlink(missing_ok=True)
            raise
        fields = app_ctx.run(lambda client: _bind_chain(client, app_ctx, derived))
        app_ctx.output.detail("PQ EVM binding", fields)
    except (ValueError, OSError, json.JSONDecodeError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1) from error


async def _authorized_wallet(client: Any, app_ctx: Any, name: str, password_stdin: bool):
    wallet = _wallet(app_ctx, name)
    if not _keyfile(app_ctx, name).is_file():
        raise ValueError(f"PQ wallet not found: {wallet.coldkey_file.path}")
    try:
        h160 = json.loads(Path(wallet.coldkeypub_file.path).read_text())["h160"]
    except (KeyError, OSError) as error:
        raise ValueError("PQ wallet H160 link is missing; re-run `btcli evm bind`") from error
    h160, address = _h160(h160)
    mapped = bittensor_core.evm_mapped_account(address)
    if bytes.fromhex(ss58_decode(wallet.coldkeypub.ss58_address)) != mapped:
        raise ValueError("PQ wallet account does not match its H160 link")
    signer = _signer(wallet, _password(app_ctx, stdin=password_stdin))
    binding = await client.query(("PqKeys", "PqCommitmentOfH160"), [h160])
    if isinstance(binding, dict):
        mirrored = await client.query(("PqKeys", "PqCommitmentOf"), [_mapped_ss58(mapped)])
        if binding != mirrored:
            raise ValueError("on-chain native PQ commitment mirror does not match this H160")
        substrate = client._substrate.raw if hasattr(client, "_substrate") else client
        await verify_pq_binding(substrate, signer)
        return signer, mapped, h160
    binding = await client.query(("PqKeys", "PqKeyOfH160"), [h160])
    if pq_public(binding) != signer.pq_public_key:
        raise ValueError("on-chain PQ binding does not match this wallet")
    mirrored = await client.query(("PqKeys", "PqKeyOf"), [_mapped_ss58(mapped)])
    if pq_public(mirrored) != pq_public(binding):
        raise ValueError("on-chain native PQ mirror does not match this H160")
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
):
    signer, _, h160 = await _authorized_wallet(client, app_ctx, name, password_stdin)
    if app_ctx.dry_run:
        return {"dry_run": True, "source": h160, "target": "0x" + target.hex()}
    call = await client._substrate.raw.compose_call(
        "PqKeys",
        "evm_call",
        {
            "source": bytes.fromhex(h160[2:]),
            "target": target,
            "input": data,
            # primitive_types::U256 SCALE-encodes as four little-endian u64 limbs.
            "value": [(value_wei >> (64 * index)) & (2**64 - 1) for index in range(4)],
            "gas_limit": gas_limit,
            "max_fee_per_gas": [(max_fee >> (64 * index)) & (2**64 - 1) for index in range(4)],
            "max_priority_fee_per_gas": None,
            "access_list": [],
        },
    )
    result = await submit_pq_call(client, call, signer)
    if not result.success or not evm_execution_succeeded(result):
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
        10_000_000_000, "--max-fee-per-gas", help="Maximum fee in wei per gas."
    ),
    password_stdin: bool = typer.Option(
        False, "--pq-wallet-password-stdin", help="Read the PQ keyfile password from stdin."
    ),
):
    """Transfer TAO from a bound H160 to an H160 or an SS58 balance account."""
    app_ctx = ctx_of(ctx)
    try:
        value = balance_to_wei(Balance.from_tao(amount))
        if dest.startswith("0x"):
            target = bytes.fromhex(normalize_h160(dest)[2:])
            data = b""
        else:
            precompile = evm_precompiles.get_precompile("balance-transfer")
            target = bytes.fromhex(precompile.address.removeprefix("0x"))
            encoded = evm_precompiles.encode_call(precompile.function("transfer"), [dest])
            data = bytes.fromhex(encoded.removeprefix("0x"))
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
        10_000_000_000, "--max-fee-per-gas", help="Maximum fee in wei per gas."
    ),
    password_stdin: bool = typer.Option(
        False, "--pq-wallet-password-stdin", help="Read the PQ keyfile password from stdin."
    ),
):
    """Execute an EVM call with the bound H160 as msg.sender and a PQ outer signature."""
    app_ctx = ctx_of(ctx)
    try:
        _, address = _h160(target)
        result = app_ctx.run(
            lambda client: _pq_evm_call(
                client,
                app_ctx,
                pq_wallet_name,
                address,
                _hex(data, "data"),
                balance_to_wei(Balance.from_tao(value)),
                gas_limit,
                max_fee,
                password_stdin,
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
