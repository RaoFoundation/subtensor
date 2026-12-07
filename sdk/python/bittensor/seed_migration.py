"""Shared CLI helpers for local Ledger and EVM seed-proof PQ migration."""

from __future__ import annotations

import asyncio
import hashlib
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
from .keyfiles import resolve_key_password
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


def reject_unsupported_tx_options(app_ctx: Any, command: str) -> None:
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
    if getattr(app_ctx, "mev_shield", None) is True:
        app_ctx.output.error(f"{command} does not support --mev-shield")
        raise typer.Exit(2)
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
            and algorithm in ("MlDsa65", "SlhDsaShake128s")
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
    migration_type: str = "ml-dsa-65",
    overwrite: bool = False,
):
    """Derive, save an encrypted PQ key, prove locally, submit unsigned, and verify."""
    reject_unsupported_tx_options(app_ctx, f"{kind} migration")
    unlock_options = unlock_options or {}
    if migration_type not in {"ml-dsa-65", "p384-rolling"}:
        raise ValueError("migration type must be ml-dsa-65 or p384-rolling")
    if kind not in {"ledger", "evm", "mini-secret"}:
        raise ValueError("seed migration must be ledger, evm, or mini-secret")
    if passphrase_stdin and kind == "mini-secret":
        app_ctx.output.error("--passphrase-stdin is not used with --zk")
        raise typer.Exit(2)
    if passphrase_stdin and not mnemonic_stdin:
        app_ctx.output.error("--passphrase-stdin requires --mnemonic-stdin")
        raise typer.Exit(2)
    prover = "migrate_proof" if kind == "mini-secret" else f"prove_{kind}_migration"
    if not hasattr(bittensor_core, prover):
        app_ctx.output.error(
            "this bittensor-core build has no local PQ prover",
            help="build the matching core with the pq-prover feature and rebuilt RISC Zero guests",
        )
        raise typer.Exit(1)

    source = None
    path = None
    try:
        if kind == "evm":
            address = normalize_h160(address)
        elif kind == "ledger":
            ss58_decode(address)
        if kind != "mini-secret":
            path = bittensor_core.parse_bip32_path(derivation_path)
        else:
            source = app_ctx.wallet()
    except (ValueError, TypeError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)

    destination = wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    if source is not None:
        try:
            pq.check_distinct_wallet_paths(source, destination)
        except ValueError as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(2)
    dest_exists = (
        Path(destination.coldkey_file.path).exists()
        or Path(destination.coldkeypub_file.path).exists()
    )
    if not overwrite and dest_exists:
        app_ctx.output.error("the PQ wallet already exists; choose a new wallet name")
        raise typer.Exit(1)

    if getattr(app_ctx, "dry_run", False):
        preview = {
            "dry_run": True,
            "kind": kind,
            "address": address,
            "scheme": migration_type,
            "pq_wallet": pq_wallet_name,
        }
        if derivation_path:
            preview["derivation_path"] = derivation_path
        app_ctx.output.detail("PQ seed migration preview", preview)
        return

    if kind != "mini-secret":
        app_ctx.output.detail("Recovery-phrase security", {"warning": PHRASE_WARNING})
        app_ctx.confirm(
            f"Expose this recovery material to local proving and bind {address}? "
            "Use only offline after a crack."
        )

    classical_scheme = 0
    derived = b""
    mini = b""
    seed = b""
    try:
        if kind == "mini-secret":
            assert source is not None
            coldkey = source.get_coldkey(wallets.resolve_wallet_password(source, **unlock_options))
            mini = pq.mini_secret(source, coldkey, seed_stdin=seed_stdin)
            classical_scheme = 1 if coldkey.crypto_type == wallets.CRYPTO_ED25519 else 0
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
            del phrase, effective_passphrase
            if kind == "ledger":
                derived = bytes(bittensor_core.derive_ledger_address(seed, path))
                target = ss58_encode(derived, 42)
            else:
                derived = bytes(bittensor_core.derive_evm_address(seed, path))
                target = normalize_h160("0x" + derived.hex())
        if target != address:
            raise ValueError(f"derived address {target} does not match supplied address {address}")
    except (ValueError, TypeError) as error:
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
        bound, committed = await asyncio.gather(
            client._substrate.raw.query("PqKeys", storage_item, [query_key]),
            client._substrate.raw.query(
                "PqKeys", "PqCommitmentOfH160" if kind == "evm" else "PqCommitmentOf", [query_key]
            ),
        )
        return await client._substrate.raw.genesis_hash(), bound, committed

    genesis, bound, committed = app_ctx.run(check)
    extra_metadata = (
        {"evmAddress": target, "h160": target, "evmEnforcement": True} if kind == "evm" else None
    )
    try:
        key = (
            bittensor_core.PqMigrationKeypair.from_mini_secret(mini)
            if kind == "mini-secret"
            else bittensor_core.PqMigrationKeypair.from_pq_seed(
                bytes(getattr(bittensor_core, f"derive_{kind}_pq_seed")(seed, path))
            )
        )
        rolling = key.p384_rolling_keypair(0) if migration_type == "p384-rolling" else None
        migration_public = (
            bytes(rolling.public_key) if rolling is not None else bytes(key.public_key)
        )
        commitment = {
            "alg": "P384Rolling" if rolling is not None else "MlDsa65",
            "hash": bytes(rolling.commitment)
            if rolling is not None
            else hashlib.blake2b(
                b"bittensor/pq-keys/commitment/v1" + b"\x01" + bytes(key.public_key),
                digest_size=32,
            ).digest(),
        }
        key_algorithm = 0 if rolling is not None else 1
        if kind != "mini-secret":
            source = SimpleNamespace(coldkeypub=wallets.Keypair(ss58_address=public_ss58))
        if bound is not None or committed is not None:
            matched, recovered_index = match_existing_binding(
                bound,
                committed,
                key=key,
                migration_type=migration_type,
                public_key=migration_public,
                commitment_hash=commitment["hash"],
                algorithm=commitment["alg"],
            )
            if not matched:
                raise ValueError("on-chain PQ key or commitment does not match the derived key")
            wallet_saved = False
            if not dest_exists or overwrite:
                password = wallets.resolve_wallet_password(destination, **unlock_options)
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
                )
                wallet_saved = True
            done_fields: dict[str, Any] = {
                "address": target,
                "scheme": migration_type,
                "pq_wallet": pq_wallet_name,
                "already_bound": True,
                "wallet_saved": wallet_saved,
            }
            if recovered_index is not None:
                done_fields["rolling_index"] = recovered_index
            app_ctx.output.detail("PQ migration already complete", done_fields)
            return
        app_ctx.output.detail(
            "Derived PQ migration", {"address": target, "derivation_path": derivation_path}
        )
        if kind == "mini-secret":
            app_ctx.confirm(
                f"Expose this recovery material to local proving and bind {target}? "
                "Use only offline after a crack."
            )
        password = wallets.resolve_wallet_password(destination, **unlock_options)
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
        )
        fields = {
            "address": target,
            "scheme": migration_type,
            "derivation_path": derivation_path,
            "pq_fingerprint": pq.fingerprint(migration_public),
            "pq_wallet": pq_wallet_name,
        }
        if kind == "evm":
            fields["evm_enforcement"] = True
        app_ctx.output.detail("Derived PQ migration", fields)
        genesis_bytes = bytes.fromhex(genesis.removeprefix("0x"))
        app_ctx.output.detail(
            "Local proving",
            {"status": "running", "note": "CPU proving may take minutes; no remote prover is used"},
        )
        if kind == "mini-secret":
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
            receipt = bytes(
                getattr(bittensor_core, prover)(
                    seed, path, derived, migration_public, key_algorithm, genesis_bytes
                )
            )
        if kind == "mini-secret":
            del mini
        else:
            del seed
    except (ValueError, TypeError, OSError) as error:
        app_ctx.output.error(f"seed migration preparation failed: {error}")
        raise typer.Exit(1)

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
            mirrored = await substrate.query(
                "PqKeys", "PqCommitmentOf", [public_ss58], block_hash=report.block_hash
            )
            if mirrored != stored:
                raise ValueError(
                    "on-chain native commitment mirror did not match the H160 commitment"
                )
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
    mapped_ss58 = ss58_encode(
        hashlib.blake2b(b"evm:" + bytes.fromhex(address[2:]), digest_size=32).digest(), 42
    )

    async def fetch(client):
        substrate = client._substrate.raw
        bound, commitment, mirrored, mirrored_commitment, frozen = await asyncio.gather(
            substrate.query("PqKeys", "PqKeyOfH160", [address]),
            substrate.query("PqKeys", "PqCommitmentOfH160", [address]),
            substrate.query("PqKeys", "PqKeyOf", [mapped_ss58]),
            substrate.query("PqKeys", "PqCommitmentOf", [mapped_ss58]),
            substrate.query("PqKeys", "EcFrozen", []),
        )
        return bound, commitment, mirrored, mirrored_commitment, frozen

    bound, commitment, mirrored, mirrored_commitment, frozen = app_ctx.run(fetch)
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
    commitment_mirror_matches = committed and commitment == mirrored_commitment
    active = (public is not None and mirrored_matches) or commitment_mirror_matches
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
    if active:
        note = "Ordinary Ethereum ECDSA transactions are refused; use PQ-signed evm_call."
    elif public is not None or committed:
        note = (
            "H160 binding/commitment exists without a matching native mirror; "
            "ordinary Ethereum ECDSA transactions are refused and PQ-signed evm_call is inactive."
        )
    elif frozen:
        note = (
            "Chain-wide EC freeze is active; ordinary Ethereum ECDSA transactions are refused. "
            "Migrate with a seed proof before using PQ-signed evm_call."
        )
    else:
        note = "No active mirrored binding; ordinary Ethereum ECDSA transactions remain available."
    app_ctx.output.detail(
        "EVM PQ migration status",
        {
            "address": address,
            "mapped_ss58": mapped_ss58,
            "bound": public is not None or committed,
            "scheme": bound.get("scheme") if isinstance(bound, dict) else None,
            "algorithm": commitment.get("alg") if committed else None,
            "commitment": commitment.get("hash") if committed else None,
            "commitment_mirror_matches": commitment_mirror_matches,
            "pq_fingerprint": pq.fingerprint(public) if public is not None else None,
            "evm_enforcement": active,
            "frozen": frozen,
            "mirrored": mirrored_fields,
            "binding": binding_fields,
            "mirror_matches": mirrored_matches,
            "note": note,
        },
    )
