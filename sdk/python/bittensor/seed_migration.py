"""Shared CLI helpers for local Ledger and EVM seed-proof PQ migration."""

from __future__ import annotations

import asyncio
import hashlib
import os
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import bittensor_core
import typer

from . import config as cfg
from . import pq_migration as pq
from . import wallets
from .evm.addresses import normalize_h160
from .keyfiles import Keyfile, resolve_key_password
from .masked_input import masked_input
from .sp_core import ss58_decode, ss58_encode

PHRASE_WARNING = (
    "WARNING: entering a hardware-wallet recovery phrase exposes every coin controlled by "
    "that phrase. Use this only on an offline machine after a classical-cryptography crack. "
    "Prefer pre-crack device-signed binding instead."
)


def read_mnemonic(*, stdin: bool) -> str:
    """Read a phrase without accepting it through argv or environment variables."""
    if stdin:
        phrase = sys.stdin.readline().rstrip("\r\n")
        if sys.stdin.read(1):
            raise ValueError("--mnemonic-stdin accepts exactly one phrase line")
    else:
        if not sys.stdin.isatty():
            raise ValueError("use --mnemonic-stdin when the phrase is piped from a local file")
        phrase = resolve_key_password(prompt="Hardware-wallet recovery phrase (input hidden): ")
    if not phrase:
        raise ValueError("a BIP-39 recovery phrase is required")
    return phrase


def read_mnemonic_and_passphrase(
    *,
    mnemonic_stdin: bool,
    passphrase_stdin: bool,
    ask_passphrase: bool = False,
) -> tuple[str, str]:
    """Read a BIP-39 phrase and optional passphrase without argv or environment leakage."""
    if passphrase_stdin and not mnemonic_stdin:
        raise ValueError("--passphrase-stdin requires --mnemonic-stdin")
    if mnemonic_stdin and not passphrase_stdin:
        return read_mnemonic(stdin=True), ""
    if mnemonic_stdin and passphrase_stdin:
        phrase_line = sys.stdin.readline()
        if phrase_line == "":
            raise ValueError("unexpected EOF while reading BIP-39 recovery phrase")
        phrase = phrase_line.rstrip("\r\n")
        if not phrase:
            raise ValueError("a BIP-39 recovery phrase is required")
        passphrase_line = sys.stdin.readline()
        if passphrase_line == "":
            raise ValueError("unexpected EOF while reading BIP-39 passphrase")
        passphrase = passphrase_line.rstrip("\r\n")
        if sys.stdin.read(1):
            raise ValueError(
                "--mnemonic-stdin with --passphrase-stdin accepts exactly two stdin lines"
            )
        return phrase, passphrase
    phrase = read_mnemonic(stdin=False)
    passphrase = ""
    if ask_passphrase and sys.stdin.isatty():
        passphrase = masked_input("Optional BIP-39 passphrase (press Enter for none): ")
    return phrase, passphrase


def reject_unsupported_tx_options(
    app_ctx: Any,
    command: str,
    *,
    allow_external_signer: bool = False,
    allow_mev_shield: bool = False,
) -> None:
    """Refuse tx-global flags that a specialized PQ migration/freeze command ignores."""
    if hasattr(app_ctx, "proxy_for"):
        proxy_for = app_ctx.proxy_for
        if proxy_for is not None and proxy_for != "self":
            app_ctx.output.error(f"{command} does not support --proxy-for")
            raise typer.Exit(2)
        if proxy_for is None:
            configured = cfg.get("proxy_for")
            if configured and configured != "self":
                app_ctx.output.error(
                    f"{command} does not support configured proxy_for ({configured!r})",
                    help="pass `--proxy-for self` to execute directly",
                )
                raise typer.Exit(2)
    if getattr(app_ctx, "force_proxy_type", None) is not None:
        app_ctx.output.error(f"{command} does not support --force-proxy-type")
        raise typer.Exit(2)
    if getattr(app_ctx, "signatory_wallet", None) or getattr(app_ctx, "signatory_wallets", None):
        app_ctx.output.error(f"{command} does not support --signatory")
        raise typer.Exit(2)
    if not allow_mev_shield and getattr(app_ctx, "mev_shield", None) is True:
        app_ctx.output.error(f"{command} does not support --mev-shield")
        raise typer.Exit(2)
    if allow_external_signer:
        return
    uses_external = (
        callable(getattr(app_ctx, "uses_external_signer", None)) and app_ctx.uses_external_signer()
    )
    signer_backend = (getattr(app_ctx, "signer_backend", None) or "").strip().lower()
    signer_address = getattr(app_ctx, "signer_address", None)
    if uses_external or signer_address or (signer_backend and signer_backend != "wallet"):
        app_ctx.output.error(
            f"{command} requires a local wallet and does not support external signers "
            "(--signer / --signer-address)"
        )
        raise typer.Exit(2)


def unsigned_extrinsic(call_data: bytes):
    """Encode a standard v4 unsigned extrinsic; composition remains in Rust core."""
    from ._transport.contract import SignedExtrinsic

    size = len(call_data) + 1
    if size < 64:
        prefix = bytes([size << 2])
    elif size < 1 << 14:
        prefix = ((size << 2) | 1).to_bytes(2, "little")
    elif size < 1 << 30:
        prefix = ((size << 2) | 2).to_bytes(4, "little")
    else:
        raise ValueError("migration extrinsic is too large")
    body = b"\x04" + call_data
    return SignedExtrinsic(
        data=prefix + body,
        extrinsic_hash="0x" + hashlib.blake2b(prefix + body, digest_size=32).hexdigest(),
    )


def binding_matches(
    bound,
    committed,
    public_key: bytes,
    commitment_hash: bytes,
    algorithm: str,
) -> bool:
    """Compare the requested key with an existing on-chain binding."""
    if bound is not None and committed is not None:
        return False
    if bound is not None:
        return (
            isinstance(bound, dict)
            and algorithm in ("MlDsa44", "MlDsa65", "SlhDsaShake128s")
            and bound.get("scheme") in (algorithm, algorithm[0].lower() + algorithm[1:])
            and pq.public_bytes(bound.get("public", b"")) == public_key
        )
    return (
        isinstance(committed, dict)
        and committed.get("alg") in (algorithm, algorithm[0].lower() + algorithm[1:])
        and pq.public_bytes(committed.get("hash", b"")) == commitment_hash
    )


def match_existing_binding(
    bound,
    committed,
    *,
    key: Any,
    migration_type: str,
    public_key: bytes,
    commitment_hash: bytes,
    algorithm: str,
) -> tuple[bool, int | None]:
    """Match an on-chain binding or commitment, scanning rolling indices when spent."""
    if binding_matches(bound, committed, public_key, commitment_hash, algorithm):
        return True, (0 if migration_type == "p384-rolling" else None)
    if (
        migration_type == "p384-rolling"
        and bound is None
        and isinstance(committed, dict)
        and committed.get("alg") in ("P384Rolling", "p384Rolling")
        and committed.get("hash") is not None
    ):
        try:
            recovered = pq.recover_rolling_keypair(key, pq.public_bytes(committed["hash"]))
        except ValueError:
            return False, None
        return True, int(recovered.index)
    return False, None


def normalize_account_value(value: Any) -> str | None:
    """Normalize an on-chain AccountId value (SS58 string or 32 bytes) to SS58-42."""
    if value is None:
        return None
    if isinstance(value, str):
        raw = value.strip()
        if raw.startswith(("0x", "0X")):
            try:
                decoded = bytes.fromhex(raw[2:])
            except ValueError:
                return None
            return ss58_encode(decoded, 42) if len(decoded) == 32 else None
        try:
            return ss58_encode(bytes(ss58_decode(raw)), 42)
        except Exception:
            return None
    if isinstance(value, (bytes, bytearray, memoryview, list, tuple)):
        try:
            decoded = bytes(value)
        except (TypeError, ValueError):
            return None
        return ss58_encode(decoded, 42) if len(decoded) == 32 else None
    return None


def normalize_h160_value(value: Any) -> str | None:
    """Normalize an on-chain H160 value (0x-hex string or 20 bytes) to lowercase 0x-hex."""
    if value is None:
        return None
    if isinstance(value, str):
        try:
            return normalize_h160(value)
        except ValueError:
            return None
    if isinstance(value, (bytes, bytearray, memoryview, list, tuple)):
        try:
            decoded = bytes(value)
        except (TypeError, ValueError):
            return None
        return ("0x" + decoded.hex()) if len(decoded) == 20 else None
    return None


def h160_commitment_links_match(
    link_account: Any,
    link_h160: Any,
    expected_account_ss58: str,
    expected_h160: str,
) -> bool:
    """Return True iff both reverse H160 commitment links match the expected pair."""
    expected_acc = normalize_account_value(expected_account_ss58)
    expected_addr = normalize_h160_value(expected_h160)
    return (
        expected_acc is not None
        and expected_addr is not None
        and normalize_account_value(link_account) == expected_acc
        and normalize_h160_value(link_h160) == expected_addr
    )


def _is_frozen_h160_p384_escape(
    bound,
    committed,
    mirrored_bound,
    mirrored_committed,
    frozen: bool,
    migration_type: str,
) -> bool:
    if (
        not frozen
        or migration_type == "p384-rolling"
        or bound is not None
        or mirrored_bound is not None
    ):
        return False
    if committed is None and mirrored_committed is None:
        return False
    for rec in (committed, mirrored_committed):
        if rec is None:
            continue
        if not isinstance(rec, dict) or rec.get("alg") not in ("P384Rolling", "p384Rolling"):
            return False
    return True


def _normalize_genesis_hash(value: str) -> str:
    raw = value.strip()
    if raw.startswith(("0x", "0X")):
        raw = raw[2:]
    try:
        decoded = bytes.fromhex(raw)
    except ValueError as error:
        raise ValueError("genesis hash must be 32 bytes of hex") from error
    if len(decoded) != 32:
        raise ValueError("genesis hash must be 32 bytes of hex")
    return "0x" + decoded.hex()


_WALLET_JSON_KEYS = frozenset(
    {
        "ss58Address",
        "secretPhrase",
        "secretSeed",
        "privateKey",
        "pqPublicKey",
        "pqInitialCommitment",
        "pqKeyType",
    }
)


def _looks_like_wallet_file(path: Path) -> bool:
    import json

    try:
        raw = path.read_bytes()
    except OSError:
        return False
    try:
        if bittensor_core.keyfile_data_is_encrypted(raw):
            return True
    except Exception:
        pass
    try:
        parsed = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return False
    return isinstance(parsed, dict) and bool(_WALLET_JSON_KEYS.intersection(parsed.keys()))


def _validate_proof_out_path(
    proof_out: Path,
    *,
    wallet_path: str | os.PathLike[str] | None,
    source: Any,
    destination: Any,
    overwrite: bool,
) -> tuple[str, int] | None:
    """Ensure ``--proof-out`` can never clobber a wallet or an existing file unexpectedly."""
    target = Path(proof_out).expanduser().resolve()
    if target.is_dir():
        return f"--proof-out points to a directory, not a file: {proof_out}", 2

    protected_files: list[Path] = []
    protected_dirs: list[Path] = []
    for wallet in (source, destination):
        if wallet is None:
            continue
        for attr in ("coldkey_file", "coldkeypub_file", "hotkey_file", "hotkeypub_file"):
            kf = getattr(wallet, attr, None)
            kf_path = getattr(kf, "path", None)
            if kf_path:
                resolved = Path(kf_path).expanduser().resolve()
                protected_files.append(resolved)
                protected_dirs.append(resolved.parent)
    if target in protected_files or target in protected_dirs:
        return (
            f"refusing to write --proof-out to a wallet path ({proof_out}); "
            "choose a separate proof file path",
            2,
        )
    if any(target.parent == wdir for wdir in protected_dirs):
        return (
            f"refusing to write --proof-out inside a wallet directory ({proof_out}); "
            "choose a separate proof file path",
            2,
        )
    if wallet_path:
        wallet_root = Path(wallet_path).expanduser().resolve()
        if target == wallet_root or wallet_root in target.parents:
            return (
                f"refusing to write --proof-out inside wallet directory {wallet_root}; "
                "choose a separate proof file path",
                2,
            )
    if target.exists():
        if _looks_like_wallet_file(target):
            return (
                f"refusing to overwrite existing wallet keyfile at --proof-out ({proof_out}); "
                "choose a separate proof file path",
                2,
            )
        if not overwrite:
            return (
                f"proof output file already exists: {proof_out}; "
                "choose a new path or pass --overwrite",
                1,
            )
    return None


def _write_proof_package(path: Path, package: dict[str, Any], *, overwrite: bool = False) -> None:
    import json

    path = Path(path)
    payload = (json.dumps(package, indent=2, sort_keys=True) + "\n").encode("utf-8")
    Keyfile(str(path))._write_data(payload, overwrite=overwrite)


def _commitment_alg_name(record: Any) -> str | None:
    if not isinstance(record, dict):
        return None
    stored_alg = record.get("alg")
    if isinstance(stored_alg, dict):
        return next(iter(stored_alg), None)
    return stored_alg if isinstance(stored_alg, str) else None


def _commitment_matches(record: Any, expected_alg: str, expected_hash: bytes) -> bool:
    if not isinstance(record, dict):
        return False
    stored_alg = _commitment_alg_name(record)
    return (
        stored_alg in (expected_alg, expected_alg[0].lower() + expected_alg[1:])
        and pq.public_bytes(record.get("hash")) == expected_hash
    )


def _is_frozen_p384_escape(bound: Any, committed: Any, frozen: Any, target_scheme: str) -> bool:
    """True when EcFrozen lets a frozen P384Rolling commitment escape to a PQ or V1 rotating key."""
    return (
        bool(frozen)
        and bound is None
        and _commitment_alg_name(committed) in ("P384Rolling", "p384Rolling")
        and target_scheme in ("ml-dsa-65", "slh-dsa-shake-128s", "hashed-sr25519", "hashed-ed25519")
    )


MAX_SURI_JUNCTIONS = 16


def _validate_substrate_suri_path(suri_path: str) -> None:
    """Validate Substrate SURI junction syntax and the ZK guest's 16-junction limit."""
    if not suri_path:
        return
    if "///" in suri_path:
        raise ValueError("pass SURI password separately rather than inside derivation_path")
    if not suri_path.startswith("/"):
        raise ValueError("Substrate SURI derivation path must be empty or start with '/'")
    count = 0
    rest = suri_path
    while rest:
        if rest.startswith("//"):
            after = rest[2:]
        elif rest.startswith("/"):
            after = rest[1:]
        else:
            raise ValueError("invalid SURI path separator")
        slash = after.find("/")
        segment = after if slash == -1 else after[:slash]
        if not segment:
            raise ValueError("empty SURI junction segment")
        count += 1
        if count > MAX_SURI_JUNCTIONS:
            raise ValueError(
                f"Substrate SURI derivation path exceeds the {MAX_SURI_JUNCTIONS}-junction limit"
            )
        rest = "" if slash == -1 else after[slash:]


def _parse_classical_scheme(name: str) -> int:
    normalized = name.strip().lower()
    if normalized == "sr25519":
        return 0
    if normalized == "ed25519":
        return 1
    raise ValueError("--classical-scheme must be sr25519 or ed25519")


async def _optional_query(
    substrate: Any,
    module: str,
    storage_function: str,
    params: list[Any],
    *,
    block_hash: str | None = None,
) -> Any:
    try:
        if block_hash is not None:
            return await substrate.query(module, storage_function, params, block_hash=block_hash)
        return await substrate.query(module, storage_function, params)
    except Exception:
        return None


def _stored_rotating_descriptor_bytes(account_record: Any) -> bytes | None:
    if not isinstance(account_record, dict):
        return None
    raw_desc = account_record.get("descriptor")
    if raw_desc is None:
        return None
    try:
        return pq.encode_rotating_descriptor(raw_desc)
    except ValueError:
        return None


def _submit_rotating_proof_package(
    app_ctx,
    *,
    package: dict[str, Any],
    proof_path: Path,
    expected_kind: str | None = None,
) -> None:
    """Submit a v2 offline V1 rotating migration proof package without secrets."""
    try:
        if package.get("version") not in (1, 2):
            raise ValueError("unsupported proof package version")
        kind = package.get("kind")
        if kind not in {"ledger", "evm", "mini-secret"}:
            raise ValueError("proof package has an invalid migration kind")
        if expected_kind is not None and kind != expected_kind:
            raise ValueError(
                f"proof package kind {kind!r} does not match requested mode {expected_kind!r}"
            )
        target = str(package["address"])
        if kind == "evm":
            target = normalize_h160(target)
            derived_h160 = bytes.fromhex(target[2:])
            bound_address = hashlib.blake2b(b"evm:" + derived_h160, digest_size=32).digest()
            public_ss58 = ss58_encode(bound_address, 42)
        else:
            ss58_decode(target)
            public_ss58 = target
        raw_descriptor = package.get("descriptor")
        if raw_descriptor is None:
            raise ValueError("proof package is missing V1 rotating descriptor")
        scheme, descriptor_dict, descriptor_bytes = pq.validate_rotating_descriptor(raw_descriptor)
        declared_scheme = package.get("scheme")
        if (
            declared_scheme is not None
            and pq.normalize_rotating_scheme(str(declared_scheme)) != scheme
        ):
            raise ValueError("proof package scheme does not match its V1 rotating descriptor")
        expected_genesis = _normalize_genesis_hash(str(package["genesis_hash"]))
        receipt = bytes.fromhex(str(package["proof"]).removeprefix("0x"))
        if not receipt:
            raise ValueError("proof package contains an empty proof")
    except (ValueError, KeyError, TypeError, OSError) as error:
        app_ctx.output.error(f"invalid proof package: {error}")
        raise typer.Exit(1)

    if getattr(app_ctx, "dry_run", False):
        app_ctx.output.detail(
            "PQ offline proof submission preview",
            {
                "dry_run": True,
                "kind": kind,
                "address": target,
                "scheme": scheme,
                "descriptor": "0x" + descriptor_bytes.hex(),
                "genesis_hash": expected_genesis,
                "proof_file": str(proof_path),
            },
        )
        return

    async def submit(client):
        substrate = client._substrate.raw
        chain_genesis = _normalize_genesis_hash(await substrate.genesis_hash())
        if chain_genesis != expected_genesis:
            raise ValueError(
                f"proof package genesis hash {expected_genesis} does not match "
                f"connected chain genesis hash {chain_genesis}"
            )
        finalized = (
            await substrate.get_chain_finalised_head()
            if hasattr(substrate, "get_chain_finalised_head")
            else None
        )

        async def _query_state(block_hash):
            frozen = bool(
                await _optional_query(substrate, "PqKeys", "EcFrozen", [], block_hash=block_hash)
            )
            migrated_native = await _optional_query(
                substrate, "PqKeys", "MigratedAccounts", [public_ss58], block_hash=block_hash
            )
            migrated_h160 = (
                await _optional_query(
                    substrate, "PqKeys", "MigratedH160", [target], block_hash=block_hash
                )
                if kind == "evm"
                else None
            )
            hashed_account = await _optional_query(
                substrate, "HashedAccounts", "Accounts", [public_ss58], block_hash=block_hash
            )
            bound_native = await _optional_query(
                substrate, "PqKeys", "PqKeyOf", [public_ss58], block_hash=block_hash
            )
            bound_h160 = (
                await _optional_query(
                    substrate, "PqKeys", "PqKeyOfH160", [target], block_hash=block_hash
                )
                if kind == "evm"
                else None
            )
            committed_native = await _optional_query(
                substrate, "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=block_hash
            )
            committed_h160 = (
                await _optional_query(
                    substrate, "PqKeys", "PqCommitmentOfH160", [target], block_hash=block_hash
                )
                if kind == "evm"
                else None
            )
            return (
                frozen,
                migrated_native,
                migrated_h160,
                hashed_account,
                bound_native,
                bound_h160,
                committed_native,
                committed_h160,
            )

        (
            frozen,
            migrated_native,
            migrated_h160,
            hashed_account,
            bound_native,
            bound_h160,
            committed_native,
            committed_h160,
        ) = await _query_state(finalized)
        if not frozen:
            frozen = bool(await _optional_query(substrate, "PqKeys", "EcFrozen", []))
        stored_desc = _stored_rotating_descriptor_bytes(hashed_account)
        already_migrated = (
            migrated_native is not None
            and (kind != "evm" or migrated_h160 is not None)
            and stored_desc == descriptor_bytes
        )
        if already_migrated:
            return None
        if migrated_native is not None or migrated_h160 is not None:
            raise ValueError(
                "on-chain migrated V1 rotating descriptor does not match this proof package"
            )
        if bound_native is not None or bound_h160 is not None:
            raise ValueError("this address already has an on-chain PQ key binding")
        has_commitment = committed_native is not None or committed_h160 is not None
        if has_commitment:
            p384_escape = (
                _is_frozen_h160_p384_escape(
                    bound_h160, committed_h160, bound_native, committed_native, frozen, scheme
                )
                if kind == "evm"
                else _is_frozen_p384_escape(bound_native, committed_native, frozen, scheme)
            )
            if not p384_escape:
                raise ValueError("this address already has an on-chain PQ commitment binding")
        if finalized is not None and not has_commitment:
            _, best_mn, best_mh, _, best_bn, best_bh, best_cn, best_ch = await _query_state(None)
            if any(x is not None for x in (best_mn, best_mh, best_bn, best_bh, best_cn, best_ch)):
                raise ValueError(
                    "an unfinalized migration or PQ binding is present in the best block; "
                    "wait for finalization before retrying"
                )
        if not frozen:
            raise ValueError(
                "emergency ZK migration is not active; PqKeys.EcFrozen must be enabled by Sudo "
                "first"
            )

        if kind == "ledger":
            function = "migrate_with_seed_proof"
            params = {
                "address": target,
                "statement": "LedgerEd25519Bip32",
                "descriptor": descriptor_dict,
                "proof": receipt,
            }
        elif kind == "mini-secret":
            function = "migrate_with_proof"
            params = {
                "address": target,
                "descriptor": descriptor_dict,
                "proof": receipt,
            }
        else:
            function = "migrate_h160_with_proof"
            params = {
                "address": target,
                "descriptor": descriptor_dict,
                "proof": receipt,
            }
        call = await substrate.compose_call("PqKeys", function, params)
        report = await substrate.submit_extrinsic(
            unsigned_extrinsic(call.data),
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not report.is_success:
            raise ValueError(f"unsigned migration failed: {report.error_message}")
        post_migrated_native = await _optional_query(
            substrate, "PqKeys", "MigratedAccounts", [public_ss58], block_hash=report.block_hash
        )
        post_hashed = await _optional_query(
            substrate, "HashedAccounts", "Accounts", [public_ss58], block_hash=report.block_hash
        )
        if (
            post_migrated_native is None
            or _stored_rotating_descriptor_bytes(post_hashed) != descriptor_bytes
        ):
            raise ValueError(
                "on-chain migrated V1 rotating descriptor did not match the proof package"
            )
        if kind == "evm":
            post_migrated_h160 = await _optional_query(
                substrate, "PqKeys", "MigratedH160", [target], block_hash=report.block_hash
            )
            if post_migrated_h160 is None:
                raise ValueError("on-chain H160 migration flag was not set")
        return report

    try:
        report = app_ctx.run(submit)
    except typer.Exit:
        raise
    except Exception as error:
        app_ctx.output.error(f"proof submission failed: {error}")
        raise typer.Exit(1)

    if report is None:
        app_ctx.output.detail(
            "PQ migration already complete",
            {
                "address": target,
                "kind": kind,
                "scheme": scheme,
                "descriptor": "0x" + descriptor_bytes.hex(),
                "already_bound": True,
                "proof_file": str(proof_path),
            },
        )
        return

    fields: dict[str, Any] = {
        "address": target,
        "kind": kind,
        "scheme": scheme,
        "descriptor": "0x" + descriptor_bytes.hex(),
        "proof_file": str(proof_path),
        "bound": True,
        "migrated": True,
        "unsigned": True,
        "fee": report.total_fee_amount,
        "block_hash": report.block_hash,
        "stored_key_verified": True,
    }
    if kind == "evm":
        fields["evm_enforcement"] = True
        fields["mirrored_key_verified"] = True
    app_ctx.output.detail("PQ seed migration complete", fields)


def submit_proof_package(
    app_ctx,
    *,
    proof_path: Path,
    expected_kind: str | None = None,
) -> None:
    """Submit a previously generated offline migration proof package without local secrets."""
    import json

    reject_unsupported_tx_options(app_ctx, "offline proof submission")
    try:
        raw_text = Path(proof_path).read_text(encoding="utf-8")
        package = json.loads(raw_text)
    except (ValueError, KeyError, TypeError, OSError) as error:
        app_ctx.output.error(f"invalid proof package: {error}")
        raise typer.Exit(1)
    if isinstance(package, dict) and (
        package.get("descriptor") is not None or package.get("version") == 2
    ):
        _submit_rotating_proof_package(
            app_ctx,
            package=package,
            proof_path=proof_path,
            expected_kind=expected_kind,
        )
        return
    try:
        if not isinstance(package, dict) or package.get("version") != 1:
            raise ValueError("unsupported proof package version")
        kind = package.get("kind")
        if kind not in {"ledger", "evm", "mini-secret"}:
            raise ValueError("proof package has an invalid migration kind")
        if expected_kind is not None and kind != expected_kind:
            raise ValueError(
                f"proof package kind {kind!r} does not match requested mode {expected_kind!r}"
            )
        target = str(package["address"])
        if kind == "evm":
            target = normalize_h160(target)
            derived_h160 = bytes.fromhex(target[2:])
            bound_address = hashlib.blake2b(b"evm:" + derived_h160, digest_size=32).digest()
            public_ss58 = ss58_encode(bound_address, 42)
        else:
            ss58_decode(target)
            public_ss58 = target
        scheme = str(package.get("scheme", "ml-dsa-65"))
        if scheme == "slh-dsa-shake-128s":
            raise ValueError(
                "SLH-DSA unsigned proof migration is replaced by HashedAccounts V1 rotating "
                "migration (hashed-sr25519 or hashed-ed25519); regenerate the proof package"
            )
        if scheme not in {"ml-dsa-65", "p384-rolling"}:
            raise ValueError("proof package has an unsupported scheme")
        expected_genesis = _normalize_genesis_hash(str(package["genesis_hash"]))
        raw_commitment = package.get("commitment")
        if not isinstance(raw_commitment, dict):
            raise ValueError("proof package is missing commitment")
        alg = str(raw_commitment.get("alg", ""))
        if alg != {"ml-dsa-65": "MlDsa65", "p384-rolling": "P384Rolling"}[scheme]:
            raise ValueError("proof package commitment algorithm does not match its scheme")
        commit_hash = bytes.fromhex(str(raw_commitment["hash"]).removeprefix("0x"))
        if len(commit_hash) != 32:
            raise ValueError("proof package commitment hash must be 32 bytes")
        commitment = {"alg": alg, "hash": commit_hash}
        receipt = bytes.fromhex(str(package["proof"]).removeprefix("0x"))
        if not receipt:
            raise ValueError("proof package contains an empty proof")
    except (ValueError, KeyError, TypeError, OSError) as error:
        app_ctx.output.error(f"invalid proof package: {error}")
        raise typer.Exit(1)

    if getattr(app_ctx, "dry_run", False):
        app_ctx.output.detail(
            "PQ offline proof submission preview",
            {
                "dry_run": True,
                "kind": kind,
                "address": target,
                "scheme": scheme,
                "genesis_hash": expected_genesis,
                "proof_file": str(proof_path),
            },
        )
        return

    storage_item = "PqKeyOf" if kind != "evm" else "PqKeyOfH160"
    commitment_item = "PqCommitmentOf" if kind != "evm" else "PqCommitmentOfH160"
    query_key = public_ss58 if kind != "evm" else target

    async def _query_frozen(substrate, block_hash):
        try:
            if block_hash is not None:
                return bool(await substrate.query("PqKeys", "EcFrozen", [], block_hash=block_hash))
            return bool(await substrate.query("PqKeys", "EcFrozen", []))
        except Exception:
            return False

    async def submit(client):
        substrate = client._substrate.raw
        chain_genesis = _normalize_genesis_hash(await substrate.genesis_hash())
        if chain_genesis != expected_genesis:
            raise ValueError(
                f"proof package genesis hash {expected_genesis} does not match "
                f"connected chain genesis hash {chain_genesis}"
            )
        finalized = (
            await substrate.get_chain_finalised_head()
            if hasattr(substrate, "get_chain_finalised_head")
            else None
        )

        async def _query_state(block_hash):
            if kind == "evm":
                if block_hash is not None:
                    return await asyncio.gather(
                        substrate.query("PqKeys", "PqKeyOfH160", [target], block_hash=block_hash),
                        substrate.query(
                            "PqKeys", "PqCommitmentOfH160", [target], block_hash=block_hash
                        ),
                        substrate.query("PqKeys", "PqKeyOf", [public_ss58], block_hash=block_hash),
                        substrate.query(
                            "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=block_hash
                        ),
                        substrate.query(
                            "PqKeys",
                            "PqCommitmentAccountOfH160",
                            [target],
                            block_hash=block_hash,
                        ),
                        substrate.query(
                            "PqKeys",
                            "PqCommitmentH160OfAccount",
                            [public_ss58],
                            block_hash=block_hash,
                        ),
                    )
                return await asyncio.gather(
                    substrate.query("PqKeys", "PqKeyOfH160", [target]),
                    substrate.query("PqKeys", "PqCommitmentOfH160", [target]),
                    substrate.query("PqKeys", "PqKeyOf", [public_ss58]),
                    substrate.query("PqKeys", "PqCommitmentOf", [public_ss58]),
                    substrate.query("PqKeys", "PqCommitmentAccountOfH160", [target]),
                    substrate.query("PqKeys", "PqCommitmentH160OfAccount", [public_ss58]),
                )
            if block_hash is not None:
                b, c = await asyncio.gather(
                    substrate.query("PqKeys", storage_item, [query_key], block_hash=block_hash),
                    substrate.query("PqKeys", commitment_item, [query_key], block_hash=block_hash),
                )
            else:
                b, c = await asyncio.gather(
                    substrate.query("PqKeys", storage_item, [query_key]),
                    substrate.query("PqKeys", commitment_item, [query_key]),
                )
            return b, c, None, None, None, None

        (
            bound,
            existing_committed,
            mirrored_bound,
            mirrored_committed,
            link_account,
            link_h160,
        ) = await _query_state(finalized)
        if (
            finalized is not None
            and bound is None
            and existing_committed is None
            and mirrored_bound is None
            and mirrored_committed is None
        ):
            best_b, best_c, best_mb, best_mc, _, _ = await _query_state(None)
            if any(x is not None for x in (best_b, best_c, best_mb, best_mc)):
                raise ValueError(
                    "an unfinalized PQ binding is present in the best block; "
                    "wait for finalization before retrying"
                )
        frozen = await _query_frozen(substrate, finalized)
        direct_public = None
        direct_scheme = "MlDsa65"
        if alg == "MlDsa65" and (bound is not None or mirrored_bound is not None):
            # The first spend reveals this key and removes the original commitment.
            # Older offline packages carry only its hash: recover the public key
            # from the revealed side, including for one-sided H160 repairs.
            record = bound if bound is not None else mirrored_bound
            if not isinstance(record, dict) or record.get("public") is None:
                raise ValueError("invalid revealed ML-DSA binding")
            direct_public = pq.public_bytes(record["public"])
            if len(direct_public) != 1952 or pq.commitment(direct_public) != commit_hash.hex():
                raise ValueError("on-chain ML-DSA binding does not match this proof package")
        if direct_public is not None:
            if kind != "evm":
                if binding_matches(bound, existing_committed, direct_public, b"", direct_scheme):
                    return None
                if (
                    bound is not None or existing_committed is not None
                ) and not _is_frozen_p384_escape(bound, existing_committed, frozen, scheme):
                    raise ValueError(
                        "on-chain PQ key or commitment does not match this proof package"
                    )
            else:
                h160_ok = binding_matches(
                    bound, existing_committed, direct_public, b"", direct_scheme
                )
                native_ok = binding_matches(
                    mirrored_bound, mirrored_committed, direct_public, b"", direct_scheme
                )
                if h160_ok and native_ok:
                    return None
                h160_ok = h160_ok or (
                    bound is None and _commitment_matches(existing_committed, alg, commit_hash)
                )
                native_ok = native_ok or (
                    mirrored_bound is None
                    and _commitment_matches(mirrored_committed, alg, commit_hash)
                )
                h160_present = bound is not None or existing_committed is not None
                native_present = mirrored_bound is not None or mirrored_committed is not None
                if (
                    (h160_present and not h160_ok) or (native_present and not native_ok)
                ) and not _is_frozen_h160_p384_escape(
                    bound, existing_committed, mirrored_bound, mirrored_committed, frozen, scheme
                ):
                    raise ValueError(
                        "on-chain PQ key or commitment does not match this proof package"
                    )
        else:
            if kind != "evm":
                if _commitment_matches(existing_committed, alg, commit_hash):
                    return None
                if (
                    bound is not None or existing_committed is not None
                ) and not _is_frozen_p384_escape(bound, existing_committed, frozen, scheme):
                    raise ValueError(
                        "on-chain PQ key or commitment does not match this proof package"
                    )
            else:
                h160_ok = bound is None and _commitment_matches(
                    existing_committed, alg, commit_hash
                )
                native_ok = mirrored_bound is None and _commitment_matches(
                    mirrored_committed, alg, commit_hash
                )
                links_ok = h160_commitment_links_match(link_account, link_h160, public_ss58, target)
                if h160_ok and native_ok and links_ok:
                    return None
                h160_present = bound is not None or existing_committed is not None
                native_present = mirrored_bound is not None or mirrored_committed is not None
                if (
                    (h160_present and not h160_ok) or (native_present and not native_ok)
                ) and not _is_frozen_h160_p384_escape(
                    bound, existing_committed, mirrored_bound, mirrored_committed, frozen, scheme
                ):
                    raise ValueError(
                        "on-chain PQ key or commitment does not match this proof package"
                    )
            if frozen and scheme == "p384-rolling":
                raise ValueError(
                    "P-384 rolling migration is disabled while EcFrozen is active; "
                    "migrate to hashed-sr25519, hashed-ed25519, or ml-dsa-65"
                )

        if kind == "ledger":
            function = "migrate_with_seed_commitment"
            params = {
                "address": target,
                "statement": "LedgerEd25519Bip32",
                "commitment": commitment,
                "proof": receipt,
            }
        elif kind == "mini-secret":
            function = "migrate_with_commitment"
            params = {
                "address": target,
                "commitment": commitment,
                "proof": receipt,
            }
        else:
            function = "migrate_h160_with_commitment"
            params = {
                "address": target,
                "commitment": commitment,
                "proof": receipt,
            }
        call = await substrate.compose_call("PqKeys", function, params)
        report = await substrate.submit_extrinsic(
            unsigned_extrinsic(call.data),
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not report.is_success:
            raise ValueError(f"unsigned migration failed: {report.error_message}")
        if direct_public is not None:
            stored = await substrate.query(
                "PqKeys", storage_item, [query_key], block_hash=report.block_hash
            )
            if not binding_matches(stored, None, direct_public, b"", direct_scheme):
                raise ValueError("on-chain PQ key did not match the proof package")
            if kind == "evm":
                mirrored = await substrate.query(
                    "PqKeys", "PqKeyOf", [public_ss58], block_hash=report.block_hash
                )
                if not binding_matches(mirrored, None, direct_public, b"", direct_scheme):
                    raise ValueError("on-chain native PQ key mirror did not match the H160 PQ key")
        else:
            stored = await substrate.query(
                "PqKeys", commitment_item, [query_key], block_hash=report.block_hash
            )
            if not _commitment_matches(stored, alg, commit_hash):
                raise ValueError("on-chain commitment did not match the proof package")
            if kind == "evm":
                mirrored, post_link_account, post_link_h160 = await asyncio.gather(
                    substrate.query(
                        "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=report.block_hash
                    ),
                    substrate.query(
                        "PqKeys",
                        "PqCommitmentAccountOfH160",
                        [target],
                        block_hash=report.block_hash,
                    ),
                    substrate.query(
                        "PqKeys",
                        "PqCommitmentH160OfAccount",
                        [public_ss58],
                        block_hash=report.block_hash,
                    ),
                )
                if not _commitment_matches(mirrored, alg, commit_hash):
                    raise ValueError(
                        "on-chain native commitment mirror did not match the H160 commitment"
                    )
                if not h160_commitment_links_match(
                    post_link_account, post_link_h160, public_ss58, target
                ):
                    raise ValueError("on-chain H160 commitment account links were not populated")
        return report

    try:
        report = app_ctx.run(submit)
    except typer.Exit:
        raise
    except Exception as error:
        app_ctx.output.error(f"proof submission failed: {error}")
        raise typer.Exit(1)

    if report is None:
        app_ctx.output.detail(
            "PQ migration already complete",
            {
                "address": target,
                "kind": kind,
                "scheme": scheme,
                "already_bound": True,
                "proof_file": str(proof_path),
            },
        )
        return

    fields: dict[str, Any] = {
        "address": target,
        "kind": kind,
        "scheme": scheme,
        "proof_file": str(proof_path),
        "bound": True,
        "unsigned": True,
        "fee": report.total_fee_amount,
        "block_hash": report.block_hash,
        "stored_key_verified": True,
    }
    if kind == "evm":
        fields["evm_enforcement"] = True
        fields["mirrored_key_verified"] = True
    app_ctx.output.detail("PQ seed migration complete", fields)


def _migrate_seed_rotating(
    app_ctx,
    *,
    kind: str,
    address: str,
    derivation_path: str,
    pq_wallet_name: str,
    mnemonic_stdin: bool,
    passphrase: str = "",
    passphrase_stdin: bool = False,
    seed_stdin: bool = False,
    unlock_options=None,
    migration_type: str = "hashed-sr25519",
    overwrite: bool = False,
    genesis_hash: str | None = None,
    proof_out: Path | None = None,
    role: str = "coldkey",
    use_mnemonic: bool = False,
    classical_scheme_name: str = "sr25519",
    recovery_slh_public: bytes | None = None,
):
    """Derive a V1 rotating wallet, prove locally, submit unsigned during EcFrozen, and verify."""
    reject_unsupported_tx_options(app_ctx, f"{kind} migration")
    unlock_options = unlock_options or {}
    if recovery_slh_public is not None:
        raise ValueError(
            "emergency ZK migration targets HashedAccounts V1 rotating wallets "
            "(hashed-sr25519 or hashed-ed25519), not SLH-DSA"
        )
    migration_type = pq.normalize_rotating_scheme(migration_type)
    if kind not in {"ledger", "evm", "mini-secret"}:
        raise ValueError("seed migration must be ledger, evm, or mini-secret")
    if role not in {"coldkey", "hotkey"}:
        raise ValueError("role must be coldkey or hotkey")
    if role == "hotkey" and kind != "mini-secret":
        raise ValueError("--hotkey migration is only supported for Substrate wallets")
    substrate_mnemonic_mode = kind == "mini-secret" and (
        use_mnemonic or mnemonic_stdin or passphrase_stdin or bool(derivation_path)
    )
    if proof_out is not None and genesis_hash is None:
        app_ctx.output.error("--genesis-hash is required with --proof-out for offline proving")
        raise typer.Exit(2)
    if genesis_hash is not None and proof_out is None:
        app_ctx.output.error("--genesis-hash is only used with --proof-out")
        raise typer.Exit(2)
    normalized_offline_genesis: str | None = None
    if genesis_hash is not None:
        try:
            normalized_offline_genesis = _normalize_genesis_hash(genesis_hash)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
    if passphrase_stdin and not mnemonic_stdin:
        app_ctx.output.error("--passphrase-stdin requires --mnemonic-stdin")
        raise typer.Exit(2)
    if substrate_mnemonic_mode and seed_stdin:
        app_ctx.output.error("--seed-stdin cannot be combined with mnemonic/SURI proving")
        raise typer.Exit(2)
    if substrate_mnemonic_mode:
        has_prover = hasattr(bittensor_core, "prove_mnemonic_migration")
    elif kind == "mini-secret":
        has_prover = hasattr(bittensor_core, "migrate_proof")
    else:
        has_prover = hasattr(bittensor_core, f"prove_{kind}_mnemonic_migration") or hasattr(
            bittensor_core, f"prove_{kind}_migration"
        )
    if not has_prover:
        app_ctx.output.error(
            "this bittensor-core build has no local PQ prover",
            help="build the matching core with the pq-prover feature and rebuilt RISC Zero guests",
        )
        raise typer.Exit(1)

    source = None
    path = None
    classical_scheme = 0
    try:
        if kind == "evm":
            address = normalize_h160(address)
        elif kind == "ledger" or substrate_mnemonic_mode:
            ss58_decode(address)
        if substrate_mnemonic_mode:
            classical_scheme = _parse_classical_scheme(classical_scheme_name)
            _validate_substrate_suri_path(derivation_path)
        elif kind != "mini-secret":
            path = bittensor_core.parse_bip32_path(derivation_path)
        else:
            source = app_ctx.wallet()
    except (ValueError, TypeError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)

    destination = (
        wallets.open_wallet(
            name=pq_wallet_name,
            hotkey=getattr(app_ctx, "hotkey_name", "default"),
            path=app_ctx.wallet_path,
        )
        if role == "hotkey"
        else wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    )
    if source is not None:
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
    if not overwrite and dest_exists:
        app_ctx.output.error("the destination wallet already exists; choose a new wallet name")
        raise typer.Exit(1)
    if proof_out is not None:
        proof_error = _validate_proof_out_path(
            proof_out,
            wallet_path=getattr(app_ctx, "wallet_path", None),
            source=source,
            destination=destination,
            overwrite=overwrite,
        )
        if proof_error is not None:
            message, exit_code = proof_error
            app_ctx.output.error(message)
            raise typer.Exit(exit_code)

    if getattr(app_ctx, "dry_run", False):
        preview = {
            "dry_run": True,
            "kind": kind,
            "address": address,
            "scheme": migration_type,
            "pq_wallet": pq_wallet_name,
        }
        if role != "coldkey":
            preview["role"] = role
        if derivation_path:
            preview["derivation_path"] = derivation_path
        if proof_out is not None:
            preview["proof_out"] = str(proof_out)
            preview["genesis_hash"] = normalized_offline_genesis
        app_ctx.output.detail("PQ seed migration preview", preview)
        return

    if kind != "mini-secret" or substrate_mnemonic_mode:
        app_ctx.output.detail("Recovery-phrase security", {"warning": PHRASE_WARNING})
        app_ctx.confirm(
            f"Expose this recovery material to local proving and migrate {address} in place to "
            f"{migration_type}? Use only offline after a crack."
        )

    derived = b""
    mini = b""
    seed = b""
    phrase = ""
    effective_passphrase = ""
    try:
        if substrate_mnemonic_mode:
            if passphrase and not passphrase_stdin:
                phrase = read_mnemonic(stdin=mnemonic_stdin)
                effective_passphrase = passphrase
            else:
                phrase, effective_passphrase = read_mnemonic_and_passphrase(
                    mnemonic_stdin=mnemonic_stdin,
                    passphrase_stdin=passphrase_stdin,
                    ask_passphrase=not mnemonic_stdin,
                )
            derived = bytes(
                bittensor_core.derive_substrate_suri_address(
                    phrase,
                    effective_passphrase or None,
                    derivation_path,
                    classical_scheme,
                )
            )
            target = ss58_encode(derived, 42)
        elif kind == "mini-secret":
            assert source is not None
            source_role_kwargs = {"role": role} if role != "coldkey" else {}
            source_password = wallets.resolve_wallet_password(
                source, **source_role_kwargs, **unlock_options
            )
            keypair = (
                source.get_hotkey(source_password)
                if role == "hotkey"
                else source.get_coldkey(source_password)
            )
            mini = pq.mini_secret(
                source, keypair, seed_stdin=seed_stdin, role=role, password=source_password
            )
            classical_scheme = 1 if keypair.crypto_type == wallets.CRYPTO_ED25519 else 0
            target = address
        else:
            assert path is not None
            if passphrase and not passphrase_stdin:
                phrase = read_mnemonic(stdin=mnemonic_stdin)
                effective_passphrase = passphrase
            else:
                phrase, effective_passphrase = read_mnemonic_and_passphrase(
                    mnemonic_stdin=mnemonic_stdin,
                    passphrase_stdin=passphrase_stdin,
                    ask_passphrase=not mnemonic_stdin,
                )
            seed = bytes(bittensor_core.bip39_seed_from_mnemonic(phrase, effective_passphrase))
            if kind == "ledger":
                derived = bytes(bittensor_core.derive_ledger_address(seed, path))
                target = ss58_encode(derived, 42)
            else:
                derived = bytes(bittensor_core.derive_evm_address(seed, path))
                target = normalize_h160("0x" + derived.hex())
        if target != address:
            raise ValueError(f"derived address {target} does not match supplied address {address}")
    except (ValueError, TypeError) as error:
        phrase = ""
        effective_passphrase = ""
        app_ctx.output.error(str(error))
        raise typer.Exit(1)

    bound_address = (
        hashlib.blake2b(b"evm:" + derived, digest_size=32).digest()
        if kind == "evm"
        else bytes(ss58_decode(target))
    )
    public_ss58 = ss58_encode(bound_address, 42)

    async def check(client):
        substrate = client._substrate.raw
        finalized = (
            await substrate.get_chain_finalised_head()
            if hasattr(substrate, "get_chain_finalised_head")
            else None
        )

        async def _query_state(block_hash):
            frozen_val = bool(
                await _optional_query(substrate, "PqKeys", "EcFrozen", [], block_hash=block_hash)
            )
            migrated_native = await _optional_query(
                substrate, "PqKeys", "MigratedAccounts", [public_ss58], block_hash=block_hash
            )
            migrated_h160 = (
                await _optional_query(
                    substrate, "PqKeys", "MigratedH160", [target], block_hash=block_hash
                )
                if kind == "evm"
                else None
            )
            hashed_account = await _optional_query(
                substrate, "HashedAccounts", "Accounts", [public_ss58], block_hash=block_hash
            )
            bound_native = await _optional_query(
                substrate, "PqKeys", "PqKeyOf", [public_ss58], block_hash=block_hash
            )
            bound_h160 = (
                await _optional_query(
                    substrate, "PqKeys", "PqKeyOfH160", [target], block_hash=block_hash
                )
                if kind == "evm"
                else None
            )
            committed_native = await _optional_query(
                substrate, "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=block_hash
            )
            committed_h160 = (
                await _optional_query(
                    substrate, "PqKeys", "PqCommitmentOfH160", [target], block_hash=block_hash
                )
                if kind == "evm"
                else None
            )
            return (
                frozen_val,
                migrated_native,
                migrated_h160,
                hashed_account,
                bound_native,
                bound_h160,
                committed_native,
                committed_h160,
            )

        (
            frozen_val,
            migrated_native,
            migrated_h160,
            hashed_account,
            bound_native,
            bound_h160,
            committed_native,
            committed_h160,
        ) = await _query_state(finalized)
        if not frozen_val:
            frozen_val = bool(await _optional_query(substrate, "PqKeys", "EcFrozen", []))
        if (
            finalized is not None
            and migrated_native is None
            and migrated_h160 is None
            and bound_native is None
            and bound_h160 is None
            and committed_native is None
            and committed_h160 is None
        ):
            _, best_mn, best_mh, _, best_bn, best_bh, best_cn, best_ch = await _query_state(None)
            if any(x is not None for x in (best_mn, best_mh, best_bn, best_bh, best_cn, best_ch)):
                raise ValueError(
                    "an unfinalized migration or PQ binding is present in the best block; "
                    "wait for finalization before retrying"
                )
        if (migrated_native is not None or migrated_h160 is not None) and not finalized:
            raise ValueError("a finalized block is required to restore a migrated rotating wallet")
        genesis_val = await substrate.genesis_hash()
        return (
            genesis_val,
            frozen_val,
            migrated_native,
            migrated_h160,
            hashed_account,
            bound_native,
            bound_h160,
            committed_native,
            committed_h160,
        )

    migrated_native = None
    migrated_h160 = None
    hashed_account = None
    bound_native = None
    bound_h160 = None
    committed_native = None
    committed_h160 = None
    if normalized_offline_genesis is not None:
        genesis, frozen = normalized_offline_genesis, True
    else:
        try:
            (
                genesis,
                frozen,
                migrated_native,
                migrated_h160,
                hashed_account,
                bound_native,
                bound_h160,
                committed_native,
                committed_h160,
            ) = app_ctx.run(check)
        except ValueError as error:
            phrase = ""
            effective_passphrase = ""
            app_ctx.output.error(str(error))
            raise typer.Exit(1)

    extra_metadata = (
        {"evmAddress": target, "h160": target, "evmEnforcement": True} if kind == "evm" else None
    )
    save_role_kwargs = {"role": role} if role != "coldkey" else {}
    crypto_type = pq.rotating_crypto_type(migration_type)
    key_algorithm = pq.rotating_key_alg(migration_type)
    try:
        if kind == "mini-secret" and not derivation_path:
            if substrate_mnemonic_mode:
                mini = bytes(
                    bittensor_core.mini_secret_from_mnemonic(phrase, effective_passphrase or None)
                )
            rotating_seed = bytes(bittensor_core.derive_hashed_v1_migration_seed(mini))
        elif substrate_mnemonic_mode:
            rotating_seed = bytes(
                bittensor_core.derive_substrate_suri_hashed_v1_seed(
                    phrase, effective_passphrase or None, derivation_path, classical_scheme
                )
            )
        elif kind == "ledger":
            rotating_seed = bytes(bittensor_core.derive_ledger_hashed_v1_seed(seed, path))
        else:
            rotating_seed = bytes(bittensor_core.derive_evm_hashed_v1_seed(seed, path))

        legacy_seed = rotating_seed
        rotating_seed = bytes(
            bittensor_core.scope_hashed_v1_migration_seed(
                legacy_seed, bound_address, bytes.fromhex(genesis.removeprefix("0x")), key_algorithm
            )
        )
        rotating_kp = wallets.Keypair.from_migrated_seed(rotating_seed, bound_address, crypto_type)
        stored_desc = _stored_rotating_descriptor_bytes(hashed_account)
        if (migrated_native is not None or migrated_h160 is not None) and stored_desc != bytes(
            rotating_kp.hashed_descriptor
        ):
            # Restore a wallet migrated by an earlier release only when its
            # finalized on-chain descriptor identifies the original derivation.
            previous = wallets.Keypair.from_migrated_seed(legacy_seed, bound_address, crypto_type)
            if stored_desc == bytes(previous.hashed_descriptor):
                rotating_seed, rotating_kp = legacy_seed, previous
        descriptor_bytes = bytes(rotating_kp.hashed_descriptor)
        descriptor_dict = pq.rotating_descriptor_dict(descriptor_bytes)
        initial_commitment = bytes(rotating_kp.hashed_commitment(0))

        if migrated_native is not None or migrated_h160 is not None:
            if (
                migrated_native is not None
                and (kind != "evm" or migrated_h160 is not None)
                and stored_desc == descriptor_bytes
            ):
                wallet_saved = False
                if not dest_exists or overwrite:
                    password = wallets.resolve_wallet_password(
                        destination, **save_role_kwargs, **unlock_options
                    )
                    if password is None:
                        password = resolve_key_password(
                            prompt="Enter new migrated wallet password: ", confirm=True
                        )
                    if password is None:
                        raise ValueError("a password is required for the encrypted wallet")
                    pq.save_migrated_rotating_wallet(
                        rotating_kp,
                        destination,
                        password,
                        overwrite=overwrite,
                        extra_public_metadata=extra_metadata,
                        **save_role_kwargs,
                    )
                    wallet_saved = True
                app_ctx.output.detail(
                    "PQ migration already complete",
                    {
                        "address": target,
                        "scheme": migration_type,
                        "descriptor": "0x" + descriptor_bytes.hex(),
                        "pq_wallet": pq_wallet_name,
                        "already_bound": True,
                        "migrated": True,
                        "wallet_saved": wallet_saved,
                    },
                )
                return
            raise ValueError(
                "on-chain migrated V1 rotating descriptor does not match the derived wallet"
            )
        if bound_native is not None or bound_h160 is not None:
            raise ValueError("this address already has an on-chain PQ key binding")
        if committed_native is not None or committed_h160 is not None:
            p384_escape = (
                _is_frozen_h160_p384_escape(
                    bound_h160,
                    committed_h160,
                    bound_native,
                    committed_native,
                    frozen,
                    migration_type,
                )
                if kind == "evm"
                else _is_frozen_p384_escape(bound_native, committed_native, frozen, migration_type)
            )
            if not p384_escape:
                raise ValueError("this address already has an on-chain PQ commitment binding")
        if not frozen:
            raise ValueError(
                "emergency ZK migration is not active; PqKeys.EcFrozen must be enabled by Sudo "
                "first"
            )

        app_ctx.output.detail(
            "Derived V1 rotating migration",
            {"address": target, "scheme": migration_type, "derivation_path": derivation_path},
        )
        if kind == "mini-secret" and not substrate_mnemonic_mode:
            app_ctx.confirm(
                f"Expose this recovery material to local proving and migrate {target} in place to "
                f"{migration_type}? Use only offline after a crack."
            )
        password = wallets.resolve_wallet_password(
            destination, **save_role_kwargs, **unlock_options
        )
        if password is None:
            password = resolve_key_password(
                prompt="Enter new migrated wallet password: ", confirm=True
            )
        if password is None:
            raise ValueError("a password is required for the encrypted wallet")
        pq.save_migrated_rotating_wallet(
            rotating_kp,
            destination,
            password,
            overwrite=overwrite,
            extra_public_metadata=extra_metadata,
            **save_role_kwargs,
        )
        fields = {
            "address": target,
            "scheme": migration_type,
            "descriptor": "0x" + descriptor_bytes.hex(),
            "derivation_path": derivation_path,
            "pq_fingerprint": pq.fingerprint(initial_commitment),
            "pq_wallet": pq_wallet_name,
        }
        if role != "coldkey":
            fields["role"] = role
        if kind == "evm":
            fields["evm_enforcement"] = True
        app_ctx.output.detail("Derived V1 rotating migration", fields)
        genesis_bytes = bytes.fromhex(genesis.removeprefix("0x"))
        app_ctx.output.detail(
            "Local proving",
            {"status": "running", "note": "CPU proving may take minutes; no remote prover is used"},
        )
        if substrate_mnemonic_mode:
            receipt = bytes(
                bittensor_core.prove_mnemonic_migration(
                    phrase,
                    initial_commitment,
                    key_algorithm,
                    genesis_bytes,
                    effective_passphrase,
                    derivation_path,
                    derived,
                    classical_scheme,
                )
            )
        elif kind == "mini-secret":
            if classical_scheme:
                receipt = bytes(
                    bittensor_core.migrate_proof(
                        mini, initial_commitment, key_algorithm, genesis_bytes, classical_scheme
                    )
                )
            else:
                receipt = bytes(
                    bittensor_core.migrate_proof(
                        mini, initial_commitment, key_algorithm, genesis_bytes
                    )
                )
        else:
            mnemonic_prover = getattr(bittensor_core, f"prove_{kind}_mnemonic_migration", None)
            if callable(mnemonic_prover):
                receipt = bytes(
                    mnemonic_prover(
                        phrase,
                        path,
                        derived,
                        initial_commitment,
                        key_algorithm,
                        genesis_bytes,
                        effective_passphrase,
                    )
                )
            else:
                receipt = bytes(
                    getattr(bittensor_core, f"prove_{kind}_migration")(
                        seed, path, derived, initial_commitment, key_algorithm, genesis_bytes
                    )
                )
        phrase = ""
        effective_passphrase = ""
        mini = b""
        seed = b""
        if proof_out is not None:
            package: dict[str, Any] = {
                "version": 2,
                "kind": kind,
                "address": target,
                "scheme": migration_type,
                "descriptor": "0x" + descriptor_bytes.hex(),
                "genesis_hash": _normalize_genesis_hash(genesis),
                "proof": "0x" + receipt.hex(),
                "pq_fingerprint": pq.fingerprint(initial_commitment),
            }
            if kind == "evm":
                package["mapped_ss58"] = public_ss58
            _write_proof_package(proof_out, package, overwrite=overwrite)
    except (ValueError, TypeError, OSError) as error:
        phrase = ""
        effective_passphrase = ""
        mini = b""
        seed = b""
        app_ctx.output.error(f"seed migration preparation failed: {error}")
        raise typer.Exit(1)

    if proof_out is not None:
        submit_cmd = (
            f"btcli evm migrate --proof-in {proof_out}"
            if kind == "evm"
            else f"btcli wallet migrate --proof-in {proof_out}"
        )
        app_ctx.output.detail(
            "PQ offline migration proof saved",
            {
                **fields,
                "offline": True,
                "submitted": False,
                "genesis_hash": _normalize_genesis_hash(genesis),
                "proof_file": str(proof_out),
                "next_step": f"transfer {proof_out} to an online machine and run `{submit_cmd}`",
            },
        )
        return

    async def submit(client):
        substrate = client._substrate.raw
        if kind == "ledger":
            function = "migrate_with_seed_proof"
            params = {
                "address": target,
                "statement": "LedgerEd25519Bip32",
                "descriptor": descriptor_dict,
                "proof": receipt,
            }
        elif kind == "mini-secret":
            function = "migrate_with_proof"
            params = {
                "address": target,
                "descriptor": descriptor_dict,
                "proof": receipt,
            }
        else:
            function = "migrate_h160_with_proof"
            params = {
                "address": target,
                "descriptor": descriptor_dict,
                "proof": receipt,
            }
        call = await substrate.compose_call("PqKeys", function, params)
        report = await substrate.submit_extrinsic(
            unsigned_extrinsic(call.data),
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not report.is_success:
            raise ValueError(f"unsigned migration failed: {report.error_message}")
        post_migrated_native = await _optional_query(
            substrate, "PqKeys", "MigratedAccounts", [public_ss58], block_hash=report.block_hash
        )
        post_hashed = await _optional_query(
            substrate, "HashedAccounts", "Accounts", [public_ss58], block_hash=report.block_hash
        )
        if (
            post_migrated_native is None
            or _stored_rotating_descriptor_bytes(post_hashed) != descriptor_bytes
        ):
            raise ValueError(
                "on-chain migrated V1 rotating descriptor did not match the derived wallet"
            )
        if kind == "evm":
            post_migrated_h160 = await _optional_query(
                substrate, "PqKeys", "MigratedH160", [target], block_hash=report.block_hash
            )
            if post_migrated_h160 is None:
                raise ValueError("on-chain H160 migration flag was not set")
        return report

    try:
        report = app_ctx.run(submit)
        if kind == "evm":
            fields["mirrored_key_verified"] = True
    except (ValueError, TypeError, OSError) as error:
        app_ctx.output.error(
            f"seed migration failed: {error}",
            note="the encrypted migrated wallet was saved; check status before retrying",
        )
        raise typer.Exit(1)
    app_ctx.output.detail(
        "PQ seed migration complete",
        {
            **fields,
            "bound": True,
            "migrated": True,
            "unsigned": True,
            "fee": report.total_fee_amount,
            "block_hash": report.block_hash,
            "stored_key_verified": True,
        },
    )


def migrate_seed(
    app_ctx,
    *,
    kind: str,
    address: str,
    derivation_path: str,
    pq_wallet_name: str,
    mnemonic_stdin: bool,
    passphrase: str = "",
    passphrase_stdin: bool = False,
    seed_stdin: bool = False,
    unlock_options=None,
    migration_type: str = "hashed-sr25519",
    overwrite: bool = False,
    genesis_hash: str | None = None,
    proof_out: Path | None = None,
    role: str = "coldkey",
    use_mnemonic: bool = False,
    classical_scheme_name: str = "sr25519",
    recovery_slh_public: bytes | None = None,
):
    """Derive, save an encrypted migrated/PQ key, prove locally, submit unsigned, and verify."""
    if migration_type in {
        "hashed-sr25519",
        "hashed-ed25519",
        "sr25519",
        "ed25519",
        "Sr25519",
        "Ed25519",
    }:
        _migrate_seed_rotating(
            app_ctx,
            kind=kind,
            address=address,
            derivation_path=derivation_path,
            pq_wallet_name=pq_wallet_name,
            mnemonic_stdin=mnemonic_stdin,
            passphrase=passphrase,
            passphrase_stdin=passphrase_stdin,
            seed_stdin=seed_stdin,
            unlock_options=unlock_options,
            migration_type=migration_type,
            overwrite=overwrite,
            genesis_hash=genesis_hash,
            proof_out=proof_out,
            role=role,
            use_mnemonic=use_mnemonic,
            classical_scheme_name=classical_scheme_name,
            recovery_slh_public=recovery_slh_public,
        )
        return
    reject_unsupported_tx_options(app_ctx, f"{kind} migration")
    unlock_options = unlock_options or {}
    slh_recovery = (
        migration_type == "slh-dsa-shake-128s"
        and recovery_slh_public is not None
        and kind == "mini-secret"
        and not derivation_path
    )
    if migration_type not in {"ml-dsa-65", "p384-rolling"} and not slh_recovery:
        raise ValueError(
            "migration type must be hashed-sr25519, hashed-ed25519, ml-dsa-65, or p384-rolling"
        )
    if slh_recovery and proof_out is not None:
        raise ValueError("SLH key recovery restores the local wallet without creating a proof")
    if kind not in {"ledger", "evm", "mini-secret"}:
        raise ValueError("seed migration must be ledger, evm, or mini-secret")
    if role not in {"coldkey", "hotkey"}:
        raise ValueError("role must be coldkey or hotkey")
    if role == "hotkey" and kind != "mini-secret":
        raise ValueError("--hotkey migration is only supported for Substrate wallets")
    substrate_mnemonic_mode = kind == "mini-secret" and (
        use_mnemonic or mnemonic_stdin or passphrase_stdin or bool(derivation_path)
    )
    if proof_out is not None and genesis_hash is None:
        app_ctx.output.error("--genesis-hash is required with --proof-out for offline proving")
        raise typer.Exit(2)
    if genesis_hash is not None and proof_out is None:
        app_ctx.output.error("--genesis-hash is only used with --proof-out")
        raise typer.Exit(2)
    normalized_offline_genesis: str | None = None
    if genesis_hash is not None:
        try:
            normalized_offline_genesis = _normalize_genesis_hash(genesis_hash)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
    if passphrase_stdin and not mnemonic_stdin:
        app_ctx.output.error("--passphrase-stdin requires --mnemonic-stdin")
        raise typer.Exit(2)
    if substrate_mnemonic_mode and seed_stdin:
        app_ctx.output.error("--seed-stdin cannot be combined with mnemonic/SURI proving")
        raise typer.Exit(2)
    if substrate_mnemonic_mode:
        has_prover = hasattr(bittensor_core, "prove_mnemonic_migration")
    elif kind == "mini-secret":
        has_prover = hasattr(bittensor_core, "migrate_proof")
    else:
        has_prover = hasattr(bittensor_core, f"prove_{kind}_mnemonic_migration") or hasattr(
            bittensor_core, f"prove_{kind}_migration"
        )
    if not has_prover and not slh_recovery:
        app_ctx.output.error(
            "this bittensor-core build has no local PQ prover",
            help="build the matching core with the pq-prover feature and rebuilt RISC Zero guests",
        )
        raise typer.Exit(1)

    source = None
    path = None
    classical_scheme = 0
    try:
        if kind == "evm":
            address = normalize_h160(address)
        elif kind == "ledger" or substrate_mnemonic_mode:
            ss58_decode(address)
        if substrate_mnemonic_mode:
            classical_scheme = _parse_classical_scheme(classical_scheme_name)
            _validate_substrate_suri_path(derivation_path)
        elif kind != "mini-secret":
            path = bittensor_core.parse_bip32_path(derivation_path)
        else:
            source = app_ctx.wallet()
    except (ValueError, TypeError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)

    destination = (
        wallets.open_wallet(
            name=pq_wallet_name,
            hotkey=getattr(app_ctx, "hotkey_name", "default"),
            path=app_ctx.wallet_path,
        )
        if role == "hotkey"
        else wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    )
    if source is not None:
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
    if not overwrite and dest_exists:
        app_ctx.output.error("the PQ wallet already exists; choose a new wallet name")
        raise typer.Exit(1)
    if proof_out is not None:
        proof_error = _validate_proof_out_path(
            proof_out,
            wallet_path=getattr(app_ctx, "wallet_path", None),
            source=source,
            destination=destination,
            overwrite=overwrite,
        )
        if proof_error is not None:
            message, exit_code = proof_error
            app_ctx.output.error(message)
            raise typer.Exit(exit_code)

    if getattr(app_ctx, "dry_run", False):
        preview = {
            "dry_run": True,
            "kind": kind,
            "address": address,
            "scheme": migration_type,
            "pq_wallet": pq_wallet_name,
        }
        if role != "coldkey":
            preview["role"] = role
        if derivation_path:
            preview["derivation_path"] = derivation_path
        if proof_out is not None:
            preview["proof_out"] = str(proof_out)
            preview["genesis_hash"] = normalized_offline_genesis
        app_ctx.output.detail("PQ seed migration preview", preview)
        return

    if kind != "mini-secret" or substrate_mnemonic_mode:
        app_ctx.output.detail("Recovery-phrase security", {"warning": PHRASE_WARNING})
        app_ctx.confirm(
            f"Expose this recovery material to local proving and bind {address}? "
            "Use only offline after a crack."
        )

    derived = b""
    mini = b""
    seed = b""
    phrase = ""
    effective_passphrase = ""
    try:
        if substrate_mnemonic_mode:
            if passphrase and not passphrase_stdin:
                phrase = read_mnemonic(stdin=mnemonic_stdin)
                effective_passphrase = passphrase
            else:
                phrase, effective_passphrase = read_mnemonic_and_passphrase(
                    mnemonic_stdin=mnemonic_stdin,
                    passphrase_stdin=passphrase_stdin,
                    ask_passphrase=not mnemonic_stdin,
                )
            derived = bytes(
                bittensor_core.derive_substrate_suri_address(
                    phrase,
                    effective_passphrase or None,
                    derivation_path,
                    classical_scheme,
                )
            )
            target = ss58_encode(derived, 42)
        elif kind == "mini-secret":
            assert source is not None
            source_role_kwargs = {"role": role} if role != "coldkey" else {}
            source_password = wallets.resolve_wallet_password(
                source, **source_role_kwargs, **unlock_options
            )
            keypair = (
                source.get_hotkey(source_password)
                if role == "hotkey"
                else source.get_coldkey(source_password)
            )
            mini = pq.mini_secret(
                source, keypair, seed_stdin=seed_stdin, role=role, password=source_password
            )
            classical_scheme = 1 if keypair.crypto_type == wallets.CRYPTO_ED25519 else 0
            target = address
        else:
            assert path is not None
            if passphrase and not passphrase_stdin:
                phrase = read_mnemonic(stdin=mnemonic_stdin)
                effective_passphrase = passphrase
            else:
                phrase, effective_passphrase = read_mnemonic_and_passphrase(
                    mnemonic_stdin=mnemonic_stdin,
                    passphrase_stdin=passphrase_stdin,
                    ask_passphrase=not mnemonic_stdin,
                )
            seed = bytes(bittensor_core.bip39_seed_from_mnemonic(phrase, effective_passphrase))
            if kind == "ledger":
                derived = bytes(bittensor_core.derive_ledger_address(seed, path))
                target = ss58_encode(derived, 42)
            else:
                derived = bytes(bittensor_core.derive_evm_address(seed, path))
                target = normalize_h160("0x" + derived.hex())
        if target != address:
            raise ValueError(f"derived address {target} does not match supplied address {address}")
    except (ValueError, TypeError) as error:
        phrase = ""
        effective_passphrase = ""
        app_ctx.output.error(str(error))
        raise typer.Exit(1)

    # The PQ migration wallet schema remains AccountId32-bound. For EVM this
    # uses the runtime's legacy public backing address only as a local identity;
    # the original H160 is retained explicitly in public metadata below.
    bound_address = (
        hashlib.blake2b(b"evm:" + derived, digest_size=32).digest()
        if kind == "evm"
        else bytes(ss58_decode(target))
    )
    public_ss58 = ss58_encode(bound_address, 42)
    storage_item = "PqKeyOf" if kind != "evm" else "PqKeyOfH160"
    query_key = public_ss58 if kind != "evm" else target

    async def check(client):
        substrate = client._substrate.raw
        commitment_item = "PqCommitmentOfH160" if kind == "evm" else "PqCommitmentOf"
        finalized = (
            await substrate.get_chain_finalised_head()
            if hasattr(substrate, "get_chain_finalised_head")
            else None
        )

        async def _query_binding(block_hash):
            if kind == "evm":
                if block_hash is not None:
                    return await asyncio.gather(
                        substrate.query("PqKeys", "PqKeyOfH160", [target], block_hash=block_hash),
                        substrate.query(
                            "PqKeys", "PqCommitmentOfH160", [target], block_hash=block_hash
                        ),
                        substrate.query("PqKeys", "PqKeyOf", [public_ss58], block_hash=block_hash),
                        substrate.query(
                            "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=block_hash
                        ),
                        substrate.query(
                            "PqKeys",
                            "PqCommitmentAccountOfH160",
                            [target],
                            block_hash=block_hash,
                        ),
                        substrate.query(
                            "PqKeys",
                            "PqCommitmentH160OfAccount",
                            [public_ss58],
                            block_hash=block_hash,
                        ),
                    )
                return await asyncio.gather(
                    substrate.query("PqKeys", "PqKeyOfH160", [target]),
                    substrate.query("PqKeys", "PqCommitmentOfH160", [target]),
                    substrate.query("PqKeys", "PqKeyOf", [public_ss58]),
                    substrate.query("PqKeys", "PqCommitmentOf", [public_ss58]),
                    substrate.query("PqKeys", "PqCommitmentAccountOfH160", [target]),
                    substrate.query("PqKeys", "PqCommitmentH160OfAccount", [public_ss58]),
                )
            if block_hash is not None:
                b, c = await asyncio.gather(
                    substrate.query("PqKeys", storage_item, [query_key], block_hash=block_hash),
                    substrate.query("PqKeys", commitment_item, [query_key], block_hash=block_hash),
                )
            else:
                b, c = await asyncio.gather(
                    substrate.query("PqKeys", storage_item, [query_key]),
                    substrate.query("PqKeys", commitment_item, [query_key]),
                )
            return b, c, None, None, None, None

        (
            bound,
            committed,
            mirrored_bound,
            mirrored_committed,
            link_account,
            link_h160,
        ) = await _query_binding(finalized)
        if (
            finalized is not None
            and bound is None
            and committed is None
            and mirrored_bound is None
            and mirrored_committed is None
        ):
            best_b, best_c, best_mb, best_mc, _, _ = await _query_binding(None)
            if any(x is not None for x in (best_b, best_c, best_mb, best_mc)):
                raise ValueError(
                    "an unfinalized PQ binding is present in the best block; "
                    "wait for finalization before retrying"
                )
        try:
            frozen = bool(
                await (
                    substrate.query("PqKeys", "EcFrozen", [], block_hash=finalized)
                    if finalized is not None
                    else substrate.query("PqKeys", "EcFrozen", [])
                )
            )
        except Exception:
            frozen = False
        genesis_val = await substrate.genesis_hash()
        if kind == "evm":
            return (
                genesis_val,
                bound,
                committed,
                frozen,
                mirrored_bound,
                mirrored_committed,
                link_account,
                link_h160,
            )
        return genesis_val, bound, committed, frozen

    mirrored_bound = None
    mirrored_committed = None
    link_account = None
    link_h160 = None
    if normalized_offline_genesis is not None or slh_recovery:
        genesis, bound, committed, frozen = normalized_offline_genesis, None, None, False
    else:
        try:
            check_result = app_ctx.run(check)
            if len(check_result) == 8:
                (
                    genesis,
                    bound,
                    committed,
                    frozen,
                    mirrored_bound,
                    mirrored_committed,
                    link_account,
                    link_h160,
                ) = check_result
            elif len(check_result) == 4:
                genesis, bound, committed, frozen = check_result
            else:
                genesis, bound, committed = check_result
                frozen = False
        except ValueError as error:
            phrase = ""
            effective_passphrase = ""
            app_ctx.output.error(str(error))
            raise typer.Exit(1)

    extra_metadata = (
        {"evmAddress": target, "h160": target, "evmEnforcement": True} if kind == "evm" else None
    )
    is_slh = migration_type == "slh-dsa-shake-128s"
    save_role_kwargs = {"role": role} if role != "coldkey" else {}
    try:
        if kind == "mini-secret" and not derivation_path:
            if substrate_mnemonic_mode:
                mini = bytes(
                    bittensor_core.mini_secret_from_mnemonic(phrase, effective_passphrase or None)
                )
            expected_slh = recovery_slh_public
            if (
                is_slh
                and isinstance(bound, dict)
                and bound.get("scheme") in ("SlhDsaShake128s", "slhDsaShake128s")
            ):
                on_chain = pq.public_bytes(bound["public"])
                if expected_slh is not None and on_chain != expected_slh:
                    raise ValueError("requested SLH recovery key differs from the on-chain binding")
                expected_slh = on_chain
            key = pq.substrate_base_migration_key(mini, migration_type, expected_slh)
        elif substrate_mnemonic_mode:
            suri_pq_seed = bytes(
                bittensor_core.derive_substrate_suri_pq_seed(
                    phrase, effective_passphrase or None, derivation_path, classical_scheme
                )
            )
            key = (
                bittensor_core.SlhPqMigrationKeypair.from_mini_secret(suri_pq_seed)
                if is_slh
                else bittensor_core.PqMigrationKeypair.from_pq_seed(suri_pq_seed)
            )
        else:
            derived_pq_seed = bytes(getattr(bittensor_core, f"derive_{kind}_pq_seed")(seed, path))
            key = (
                bittensor_core.SlhPqMigrationKeypair.from_mini_secret(derived_pq_seed)
                if is_slh
                else bittensor_core.PqMigrationKeypair.from_pq_seed(derived_pq_seed)
            )
        rolling = key.p384_rolling_keypair(0) if migration_type == "p384-rolling" else None
        migration_public = (
            bytes(rolling.public_key) if rolling is not None else bytes(key.public_key)
        )
        if is_slh:
            commitment = None
            expected_alg = "SlhDsaShake128s"
            expected_hash = b""
            key_algorithm = 2
        else:
            commitment = {
                "alg": "P384Rolling" if rolling is not None else "MlDsa65",
                "hash": bytes(rolling.commitment)
                if rolling is not None
                else hashlib.blake2b(
                    b"bittensor/pq-keys/commitment/v1" + b"\x01" + bytes(key.public_key),
                    digest_size=32,
                ).digest(),
            }
            expected_alg = commitment["alg"]
            expected_hash = commitment["hash"]
            key_algorithm = 0 if rolling is not None else 1
        if kind != "mini-secret" or substrate_mnemonic_mode:
            pub_kp = wallets.Keypair(ss58_address=public_ss58)
            source = SimpleNamespace(coldkeypub=pub_kp, hotkeypub=pub_kp)
        repair_direct_mldsa = False

        def _finish_already_complete(recovered_idx: int | None) -> None:
            wallet_saved = False
            if not dest_exists or overwrite:
                password = wallets.resolve_wallet_password(
                    destination, **save_role_kwargs, **unlock_options
                )
                if password is None:
                    password = resolve_key_password(
                        prompt="Enter new PQ wallet password: ", confirm=True
                    )
                if password is None:
                    raise ValueError("a password is required for the encrypted PQ wallet")
                pq.save_wallet(
                    key,
                    source,
                    destination,
                    password,
                    pq_key_type=migration_type,
                    overwrite=overwrite,
                    extra_public_metadata=extra_metadata,
                    **save_role_kwargs,
                )
                wallet_saved = True
            done_fields: dict[str, Any] = {
                "address": target,
                "scheme": migration_type,
                "pq_wallet": pq_wallet_name,
                **({} if slh_recovery else {"already_bound": True}),
                "wallet_saved": wallet_saved,
            }
            if recovered_idx is not None:
                done_fields["rolling_index"] = recovered_idx
            app_ctx.output.detail(
                "SLH wallet recovered" if slh_recovery else "PQ migration already complete",
                done_fields,
            )

        if slh_recovery:
            if migration_public != recovery_slh_public:
                raise ValueError("recovered SLH key does not match the requested public key")
            _finish_already_complete(None)
            return

        if kind != "evm":
            if bound is not None or committed is not None:
                matched, recovered_index = match_existing_binding(
                    bound,
                    committed,
                    key=key,
                    migration_type=migration_type,
                    public_key=migration_public,
                    commitment_hash=expected_hash,
                    algorithm=expected_alg,
                )
                if matched:
                    _finish_already_complete(recovered_index)
                    return
                if not _is_frozen_p384_escape(bound, committed, frozen, migration_type):
                    raise ValueError("on-chain PQ key or commitment does not match the derived key")
        else:
            h160_present = bound is not None or committed is not None
            native_present = mirrored_bound is not None or mirrored_committed is not None
            if h160_present or native_present:
                h160_matched, h160_index = (
                    match_existing_binding(
                        bound,
                        committed,
                        key=key,
                        migration_type=migration_type,
                        public_key=migration_public,
                        commitment_hash=expected_hash,
                        algorithm=expected_alg,
                    )
                    if h160_present
                    else (False, None)
                )
                native_matched, native_index = (
                    match_existing_binding(
                        mirrored_bound,
                        mirrored_committed,
                        key=key,
                        migration_type=migration_type,
                        public_key=migration_public,
                        commitment_hash=expected_hash,
                        algorithm=expected_alg,
                    )
                    if native_present
                    else (False, None)
                )
                if h160_present and native_present:
                    same_kind = (bound is not None and mirrored_bound is not None) or (
                        committed is not None and mirrored_committed is not None
                    )
                    if same_kind and h160_matched and native_matched and h160_index == native_index:
                        if bound is not None:
                            _finish_already_complete(h160_index)
                            return
                        if h160_commitment_links_match(
                            link_account, link_h160, public_ss58, target
                        ):
                            _finish_already_complete(h160_index)
                            return
                        # Both commitments match, but reverse account links are missing (#37):
                        # repair on-chain using the matching (possibly rotated) commitment.
                        if (
                            migration_type == "p384-rolling"
                            and h160_index is not None
                            and h160_index != 0
                        ):
                            rolling = key.p384_rolling_keypair(h160_index)
                            migration_public = bytes(rolling.public_key)
                            commitment = {
                                "alg": "P384Rolling",
                                "hash": bytes(rolling.commitment),
                            }
                            expected_hash = commitment["hash"]
                    elif (
                        migration_type == "ml-dsa-65"
                        and h160_matched
                        and native_matched
                        and not same_kind
                    ):
                        repair_direct_mldsa = True
                    elif not _is_frozen_h160_p384_escape(
                        bound,
                        committed,
                        mirrored_bound,
                        mirrored_committed,
                        frozen,
                        migration_type,
                    ):
                        raise ValueError(
                            "on-chain PQ key or commitment does not match the derived key"
                        )
                else:
                    # Strictly one-sided H160 or native record (#37): repair the missing side
                    # instead of short-circuiting.
                    side_bound = bound if h160_present else mirrored_bound
                    side_matched, side_index = (
                        (h160_matched, h160_index)
                        if h160_present
                        else (native_matched, native_index)
                    )
                    if side_matched:
                        if side_bound is not None and migration_type == "ml-dsa-65":
                            repair_direct_mldsa = True
                        elif (
                            migration_type == "p384-rolling"
                            and side_index is not None
                            and side_index != 0
                        ):
                            rolling = key.p384_rolling_keypair(side_index)
                            migration_public = bytes(rolling.public_key)
                            commitment = {
                                "alg": "P384Rolling",
                                "hash": bytes(rolling.commitment),
                            }
                            expected_hash = commitment["hash"]
                    elif not _is_frozen_h160_p384_escape(
                        bound,
                        committed,
                        mirrored_bound,
                        mirrored_committed,
                        frozen,
                        migration_type,
                    ):
                        raise ValueError(
                            "on-chain PQ key or commitment does not match the derived key"
                        )
        if frozen and migration_type == "p384-rolling":
            raise ValueError(
                "P-384 rolling migration is disabled while EcFrozen is active; "
                "migrate to hashed-sr25519, hashed-ed25519, or ml-dsa-65"
            )
        app_ctx.output.detail(
            "Derived PQ migration", {"address": target, "derivation_path": derivation_path}
        )
        if kind == "mini-secret" and not substrate_mnemonic_mode:
            app_ctx.confirm(
                f"Expose this recovery material to local proving and bind {target}? "
                "Use only offline after a crack."
            )
        password = wallets.resolve_wallet_password(
            destination, **save_role_kwargs, **unlock_options
        )
        if password is None:
            password = resolve_key_password(prompt="Enter new PQ wallet password: ", confirm=True)
        if password is None:
            raise ValueError("a password is required for the encrypted PQ wallet")
        pq.save_wallet(
            key,
            source,
            destination,
            password,
            pq_key_type=migration_type,
            overwrite=overwrite,
            extra_public_metadata=extra_metadata,
            **save_role_kwargs,
        )
        fields = {
            "address": target,
            "scheme": migration_type,
            "derivation_path": derivation_path,
            "pq_fingerprint": pq.fingerprint(migration_public),
            "pq_wallet": pq_wallet_name,
        }
        if role != "coldkey":
            fields["role"] = role
        if kind == "evm":
            fields["evm_enforcement"] = True
        app_ctx.output.detail("Derived PQ migration", fields)
        genesis_bytes = bytes.fromhex(genesis.removeprefix("0x"))
        app_ctx.output.detail(
            "Local proving",
            {"status": "running", "note": "CPU proving may take minutes; no remote prover is used"},
        )
        if substrate_mnemonic_mode:
            receipt = bytes(
                bittensor_core.prove_mnemonic_migration(
                    phrase,
                    migration_public,
                    key_algorithm,
                    genesis_bytes,
                    effective_passphrase,
                    derivation_path,
                    derived,
                    classical_scheme,
                )
            )
        elif kind == "mini-secret":
            if classical_scheme:
                receipt = bytes(
                    bittensor_core.migrate_proof(
                        mini, migration_public, key_algorithm, genesis_bytes, classical_scheme
                    )
                )
            else:
                receipt = bytes(
                    bittensor_core.migrate_proof(
                        mini, migration_public, key_algorithm, genesis_bytes
                    )
                )
        else:
            mnemonic_prover = getattr(bittensor_core, f"prove_{kind}_mnemonic_migration", None)
            if callable(mnemonic_prover):
                receipt = bytes(
                    mnemonic_prover(
                        phrase,
                        path,
                        derived,
                        migration_public,
                        key_algorithm,
                        genesis_bytes,
                        effective_passphrase,
                    )
                )
            else:
                receipt = bytes(
                    getattr(bittensor_core, f"prove_{kind}_migration")(
                        seed, path, derived, migration_public, key_algorithm, genesis_bytes
                    )
                )
        phrase = ""
        effective_passphrase = ""
        mini = b""
        seed = b""
        if proof_out is not None:
            package: dict[str, Any] = {
                "version": 1,
                "kind": kind,
                "address": target,
                "scheme": migration_type,
                "genesis_hash": _normalize_genesis_hash(genesis),
                "proof": "0x" + receipt.hex(),
                "pq_fingerprint": pq.fingerprint(migration_public),
            }
            if is_slh:
                package["pq_public"] = "0x" + migration_public.hex()
            else:
                assert commitment is not None
                package["commitment"] = {
                    "alg": commitment["alg"],
                    "hash": "0x" + commitment["hash"].hex(),
                }
            if kind == "evm":
                package["mapped_ss58"] = public_ss58
            _write_proof_package(proof_out, package, overwrite=overwrite)
    except (ValueError, TypeError, OSError) as error:
        phrase = ""
        effective_passphrase = ""
        mini = b""
        seed = b""
        app_ctx.output.error(f"seed migration preparation failed: {error}")
        raise typer.Exit(1)

    if proof_out is not None:
        submit_cmd = (
            f"btcli evm migrate --proof-in {proof_out}"
            if kind == "evm"
            else f"btcli wallet migrate --proof-in {proof_out}"
        )
        app_ctx.output.detail(
            "PQ offline migration proof saved",
            {
                **fields,
                "offline": True,
                "submitted": False,
                "genesis_hash": _normalize_genesis_hash(genesis),
                "proof_file": str(proof_out),
                "next_step": f"transfer {proof_out} to an online machine and run `{submit_cmd}`",
            },
        )
        return

    async def submit(client):
        substrate = client._substrate.raw
        if kind == "ledger":
            function = "migrate_with_seed_commitment"
            params = {
                "address": target,
                "statement": "LedgerEd25519Bip32",
                "commitment": commitment,
                "proof": receipt,
            }
        elif kind == "mini-secret":
            function = "migrate_with_commitment"
            params = {
                "address": target,
                "commitment": commitment,
                "proof": receipt,
            }
        else:
            function = "migrate_h160_with_commitment"
            params = {
                "address": target,
                "commitment": commitment,
                "proof": receipt,
            }
        call = await substrate.compose_call("PqKeys", function, params)
        report = await substrate.submit_extrinsic(
            unsigned_extrinsic(call.data),
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not report.is_success:
            raise ValueError(f"unsigned migration failed: {report.error_message}")
        if is_slh or repair_direct_mldsa:
            direct_alg = "MlDsa65" if repair_direct_mldsa else "SlhDsaShake128s"
            stored = await substrate.query(
                "PqKeys", storage_item, [query_key], block_hash=report.block_hash
            )
            if not binding_matches(stored, None, migration_public, b"", direct_alg):
                raise ValueError("on-chain PQ key did not match the derived key")
            if kind == "evm":
                mirrored = await substrate.query(
                    "PqKeys", "PqKeyOf", [public_ss58], block_hash=report.block_hash
                )
                if not binding_matches(mirrored, None, migration_public, b"", direct_alg):
                    raise ValueError("on-chain native PQ key mirror did not match the H160 PQ key")
        else:
            assert commitment is not None
            commitment_item = "PqCommitmentOf" if kind != "evm" else "PqCommitmentOfH160"
            stored = await substrate.query(
                "PqKeys", commitment_item, [query_key], block_hash=report.block_hash
            )
            if (
                not isinstance(stored, dict)
                or stored.get("alg")
                not in (commitment["alg"], commitment["alg"][0].lower() + commitment["alg"][1:])
                or pq.public_bytes(stored.get("hash")) != commitment["hash"]
            ):
                raise ValueError("on-chain commitment did not match the derived key")
            if kind == "evm":
                mirrored, post_link_account, post_link_h160 = await asyncio.gather(
                    substrate.query(
                        "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=report.block_hash
                    ),
                    substrate.query(
                        "PqKeys",
                        "PqCommitmentAccountOfH160",
                        [target],
                        block_hash=report.block_hash,
                    ),
                    substrate.query(
                        "PqKeys",
                        "PqCommitmentH160OfAccount",
                        [public_ss58],
                        block_hash=report.block_hash,
                    ),
                )
                if mirrored != stored:
                    raise ValueError(
                        "on-chain native commitment mirror did not match the H160 commitment"
                    )
                if not h160_commitment_links_match(
                    post_link_account, post_link_h160, public_ss58, target
                ):
                    raise ValueError("on-chain H160 commitment account links were not populated")
        return report

    try:
        report = app_ctx.run(submit)
        if kind == "evm":
            fields["mirrored_key_verified"] = True
    except (ValueError, TypeError, OSError) as error:
        app_ctx.output.error(
            f"seed migration failed: {error}",
            note="the encrypted local PQ wallet was saved; check status before retrying",
        )
        raise typer.Exit(1)
    app_ctx.output.detail(
        "PQ seed migration complete",
        {
            **fields,
            "bound": True,
            "unsigned": True,
            "fee": report.total_fee_amount,
            "block_hash": report.block_hash,
            "stored_key_verified": True,
        },
    )


def h160_status(app_ctx, address: str):
    try:
        address = normalize_h160(address)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)
    legacy_mapped_ss58 = ss58_encode(
        hashlib.blake2b(b"evm:" + bytes.fromhex(address[2:]), digest_size=32).digest(), 42
    )

    async def fetch(client):
        substrate = client._substrate.raw
        mapped_ss58, is_evm_alias = await pq.resolve_h160_mapped_account(substrate, address)
        (
            bound,
            commitment,
            mirrored,
            mirrored_commitment,
            link_account,
            link_h160,
            frozen,
            account_code,
            migrated_h160,
            migrated_native,
            hashed_account,
        ) = await asyncio.gather(
            substrate.query("PqKeys", "PqKeyOfH160", [address]),
            substrate.query("PqKeys", "PqCommitmentOfH160", [address]),
            substrate.query("PqKeys", "PqKeyOf", [mapped_ss58]),
            substrate.query("PqKeys", "PqCommitmentOf", [mapped_ss58]),
            substrate.query("PqKeys", "PqCommitmentAccountOfH160", [address]),
            substrate.query("PqKeys", "PqCommitmentH160OfAccount", [mapped_ss58]),
            substrate.query("PqKeys", "EcFrozen", []),
            substrate.query("EVM", "AccountCodes", [address]),
            _optional_query(substrate, "PqKeys", "MigratedH160", [address]),
            _optional_query(substrate, "PqKeys", "MigratedAccounts", [mapped_ss58]),
            _optional_query(substrate, "HashedAccounts", "Accounts", [mapped_ss58]),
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
        return (
            bound,
            commitment,
            mirrored,
            mirrored_commitment,
            link_account,
            link_h160,
            frozen,
            mapped_ss58,
            is_evm_alias,
            has_contract_code,
            migrated_h160 is not None,
            migrated_native is not None,
            hashed_account,
        )

    fetch_result = app_ctx.run(fetch)
    mapped_ss58 = legacy_mapped_ss58
    is_evm_alias = False
    has_contract_code = False
    migrated_h160 = False
    migrated_native = False
    hashed_account = None
    if len(fetch_result) == 13:
        (
            bound,
            commitment,
            mirrored,
            mirrored_commitment,
            link_account,
            link_h160,
            frozen,
            mapped_ss58,
            is_evm_alias,
            has_contract_code,
            migrated_h160,
            migrated_native,
            hashed_account,
        ) = fetch_result
    elif len(fetch_result) == 10:
        (
            bound,
            commitment,
            mirrored,
            mirrored_commitment,
            link_account,
            link_h160,
            frozen,
            mapped_ss58,
            is_evm_alias,
            has_contract_code,
        ) = fetch_result
    elif len(fetch_result) == 7:
        (
            bound,
            commitment,
            mirrored,
            mirrored_commitment,
            link_account,
            link_h160,
            frozen,
        ) = fetch_result
    else:
        bound, commitment, mirrored, mirrored_commitment, frozen = fetch_result
        link_account, link_h160 = None, None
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
    mirrored_matches = (
        isinstance(bound, dict)
        and isinstance(mirrored, dict)
        and mirrored.get("scheme") == bound.get("scheme")
        and pq.public_bytes(mirrored.get("public")) == public
    )
    committed = isinstance(commitment, dict)
    pq_bound_active = (
        public is not None
        or committed
        or (isinstance(mirrored, dict) and mirrored.get("public") is not None)
        or isinstance(mirrored_commitment, dict)
    )
    migrated_active = (
        bool(migrated_h160)
        and bool(migrated_native)
        and rotating_desc is not None
        and not pq_bound_active
    )
    active_rotating_desc = None if pq_bound_active else rotating_desc
    active_rotating_scheme = None if pq_bound_active else rotating_scheme
    active_rotating_generation = None if pq_bound_active else rotating_generation
    commitments_equal = committed and commitment == mirrored_commitment
    commitment_links_match = committed and h160_commitment_links_match(
        link_account, link_h160, mapped_ss58, address
    )
    commitment_mirror_matches = commitments_equal and commitment_links_match
    active = (
        migrated_active or (public is not None and mirrored_matches) or commitment_mirror_matches
    )
    binding_fields = (
        {
            "scheme": bound.get("scheme"),
            "pq_key": "0x" + public.hex(),
        }
        if public is not None
        else None
    )
    mirrored_fields = (
        {
            "scheme": mirrored.get("scheme"),
            "pq_key": "0x" + pq.public_bytes(mirrored.get("public")).hex(),
        }
        if isinstance(mirrored, dict) and mirrored.get("public") is not None
        else None
    )
    native_present = (
        isinstance(mirrored, dict) and mirrored.get("public") is not None
    ) or isinstance(mirrored_commitment, dict)
    frozen_rolling = (
        frozen
        and commitment_links_match
        and commitments_equal
        and _commitment_alg_name(commitment) in ("P384Rolling", "p384Rolling")
    )
    if migrated_active:
        note = (
            "Migrated in place to a HashedAccounts V1 rotating wallet; ordinary Ethereum ECDSA "
            "transactions are refused; sign PqKeys::evm_call with the migrated rotating wallet."
        )
    elif frozen_rolling:
        note = (
            "EC freeze disables this P-384 signing key. If you have the original Ethereum "
            "mnemonic, its passphrase and derivation path, use a seed proof to recover to "
            "ML-DSA-65 or SLH-DSA-SHAKE-128s before submitting an EVM transaction, or request "
            "root governance recovery (`btcli wallet recover-pq`) if the seed is lost."
        )
    elif active:
        note = "Ordinary Ethereum ECDSA transactions are refused; use PQ-signed evm_call."
    elif commitments_equal and not commitment_links_match:
        note = (
            "H160 and native commitments match, but reverse account links are missing; "
            "ordinary Ethereum ECDSA transactions are refused and PQ-signed evm_call is inactive. "
            "Complete the binding with `btcli evm bind` or `btcli evm migrate`."
        )
    elif public is not None or committed:
        note = (
            "H160 binding/commitment exists without a matching native mirror; "
            "ordinary Ethereum ECDSA transactions are refused and PQ-signed evm_call is inactive. "
            "Complete the binding with `btcli evm bind` or `btcli evm migrate`."
        )
    elif native_present:
        note = (
            "Mapped native PQ binding/commitment exists without a matching H160 record; "
            "ordinary Ethereum ECDSA transactions are refused and PQ-signed evm_call is inactive. "
            "Complete the binding with `btcli evm bind` or `btcli evm migrate`."
        )
    elif frozen:
        if is_evm_alias:
            note = (
                "Chain-wide EC freeze is active and this H160 is a registered EvmAlias; "
                "recover through root governance (`btcli wallet recover-pq`)."
            )
        elif has_contract_code:
            note = (
                "Chain-wide EC freeze is active and this H160 is a smart contract (e.g., Safe); "
                "recover through root governance (`btcli wallet recover-pq`)."
            )
        else:
            note = (
                "Chain-wide EC freeze is active; ordinary Ethereum ECDSA transactions are refused. "
                "Migrate with a seed proof before using PQ-signed evm_call, or request root "
                "governance recovery (`btcli wallet recover-pq`) if the seed is lost."
            )
    elif is_evm_alias:
        note = (
            f"Registered EvmAlias owned by {mapped_ss58}; ordinary Ethereum ECDSA transactions are "
            "refused. Use the owner account natively, or bind H160 PQ execution through root "
            "governance (`btcli wallet recover-pq`)."
        )
    elif has_contract_code:
        note = (
            "Smart contract (e.g., Safe) without a PQ binding; bind through root governance "
            "(`btcli wallet recover-pq`) if contract-origin PQ execution is needed."
        )
    else:
        note = "No active mirrored binding; ordinary Ethereum ECDSA transactions remain available."
    app_ctx.output.detail(
        "EVM PQ migration status",
        {
            "address": address,
            "mapped_ss58": mapped_ss58,
            "evm_alias": is_evm_alias,
            "is_contract": has_contract_code,
            "migrated": migrated_active,
            "rotating_scheme": active_rotating_scheme,
            "rotating_generation": active_rotating_generation,
            "rotating_descriptor": "0x" + active_rotating_desc.hex()
            if active_rotating_desc is not None
            else None,
            "bound": migrated_active or public is not None or committed,
            "scheme": (
                rotating_scheme
                if migrated_active
                else (bound.get("scheme") if isinstance(bound, dict) else None)
            ),
            "algorithm": commitment.get("alg") if committed else None,
            "commitment": commitment.get("hash") if committed else None,
            "commitment_links_match": commitment_links_match,
            "commitment_mirror_matches": commitment_mirror_matches,
            "pq_fingerprint": pq.fingerprint(public) if public is not None else None,
            "evm_enforcement": active,
            "pq_evm_call_available": active and not frozen_rolling,
            "frozen": frozen,
            "mirrored": mirrored_fields,
            "binding": binding_fields,
            "mirror_matches": mirrored_matches,
            "note": note,
        },
    )
