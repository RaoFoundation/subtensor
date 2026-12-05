"""Shared CLI helpers for local Ledger and EVM seed-proof PQ migration."""

from __future__ import annotations

import hashlib
import sys
from pathlib import Path

import bittensor_core
import typer

from . import pq_migration as pq
from . import wallets
from .evm.addresses import normalize_h160
from .keyfiles import resolve_key_password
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


def migrate_seed(
    app_ctx,
    *,
    kind: str,
    address: str,
    derivation_path: str,
    pq_wallet_name: str,
    mnemonic_stdin: bool,
    passphrase: str = "",
    seed_stdin: bool = False,
    unlock_options=None,
):
    """Derive, save an encrypted PQ key, prove locally, submit unsigned, and verify."""
    unlock_options = unlock_options or {}
    if kind not in {"ledger", "evm", "mini-secret"}:
        raise ValueError("seed migration must be ledger, evm, or mini-secret")
    prover = "migrate_proof" if kind == "mini-secret" else f"prove_{kind}_migration"
    if not hasattr(bittensor_core, prover):
        app_ctx.output.error(
            "this bittensor-core build has no local PQ prover",
            help="build the matching core with the pq-prover feature and rebuilt RISC Zero guests",
        )
        raise typer.Exit(1)
    if kind != "mini-secret":
        app_ctx.output.detail("Recovery-phrase security", {"warning": PHRASE_WARNING})
    try:
        if kind == "mini-secret":
            source = app_ctx.wallet()
            coldkey = source.get_coldkey(wallets.resolve_wallet_password(source, **unlock_options))
            mini = pq.mini_secret(source, coldkey, seed_stdin=seed_stdin)
            target = address
        else:
            path = bittensor_core.parse_bip32_path(derivation_path)
            phrase = read_mnemonic(stdin=mnemonic_stdin)
            seed = bytes(bittensor_core.bip39_seed_from_mnemonic(phrase, passphrase))
            del phrase
            if kind == "ledger":
                derived = bytes(bittensor_core.derive_ledger_address(seed, path))
                target = ss58_encode(derived, 42)
            else:
                derived = bytes(bittensor_core.derive_evm_address(seed, path))
                target = normalize_h160("0x" + derived.hex())
                address = normalize_h160(address)
        if target != address:
            raise ValueError(f"derived address {target} does not match supplied address {address}")
    except (ValueError, TypeError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)

    destination = wallets.open_wallet(name=pq_wallet_name, path=app_ctx.wallet_path)
    if (
        Path(destination.coldkey_file.path).exists()
        or Path(destination.coldkeypub_file.path).exists()
    ):
        app_ctx.output.error("the PQ wallet already exists; choose a new wallet name")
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
        bound = await client._substrate.raw.query("PqKeys", storage_item, [query_key])
        return await client._substrate.raw.genesis_hash(), bound

    genesis, bound = app_ctx.run(check)
    if bound is not None:
        app_ctx.output.error("this address already has an on-chain PQ key binding")
        raise typer.Exit(1)
    try:
        if kind == "mini-secret":
            key = bittensor_core.PqMigrationKeypair.from_mini_secret(mini)
        else:
            pq_seed = bytes(getattr(bittensor_core, f"derive_{kind}_pq_seed")(seed, path))
            key = bittensor_core.PqMigrationKeypair.from_pq_seed(pq_seed)
            del pq_seed
        app_ctx.output.detail(
            "Derived PQ migration", {"address": target, "derivation_path": derivation_path}
        )
        app_ctx.confirm(
            f"Expose this recovery material to local proving and bind {target}? "
            "Use only offline after a crack."
        )
        password = wallets.resolve_wallet_password(destination, **unlock_options)
        if password is None:
            password = resolve_key_password(prompt="Enter new PQ wallet password: ", confirm=True)
        if password is None:
            raise ValueError("a password is required for the encrypted PQ wallet")
        if kind != "mini-secret":
            from types import SimpleNamespace

            source = SimpleNamespace(coldkeypub=wallets.Keypair(ss58_address=public_ss58))
        pq.save_wallet(key, source, destination, password)
        if kind == "evm":
            import json

            public_path = Path(destination.coldkeypub_file.path)
            metadata = json.loads(public_path.read_text())
            metadata.update(evmAddress=target, h160=target, evmEnforcement=True)
            public_path.write_text(json.dumps(metadata))
        fields = {
            "address": target,
            "scheme": "ml-dsa-65",
            "derivation_path": derivation_path,
            "pq_fingerprint": pq.fingerprint(bytes(key.public_key)),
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
            receipt = bytes(
                bittensor_core.migrate_proof(mini, bytes(key.public_key), genesis_bytes)
            )
        else:
            receipt = bytes(
                getattr(bittensor_core, prover)(
                    seed, path, derived, bytes(key.public_key), genesis_bytes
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
            function = "migrate_with_seed_proof"
            params = {
                "address": target,
                "statement": "LedgerEd25519Bip32",
                "scheme": "MlDsa65",
                "pq_public": bytes(key.public_key),
                "proof": receipt,
            }
        elif kind == "mini-secret":
            function = "migrate_with_proof"
            params = {
                "address": target,
                "scheme": "MlDsa65",
                "pq_public": bytes(key.public_key),
                "proof": receipt,
            }
        else:
            function = "migrate_h160_with_proof"
            params = {
                "address": target,
                "scheme": "MlDsa65",
                "pq_public": bytes(key.public_key),
                "proof": receipt,
            }
        call = await substrate.compose_call("PqKeys", function, params)
        report = await substrate.submit_extrinsic(
            unsigned_extrinsic(call.data), wait_for_inclusion=True
        )
        if not report.is_success:
            raise ValueError(f"unsigned migration failed: {report.error_message}")
        stored = await substrate.query("PqKeys", storage_item, [query_key])
        if not isinstance(stored, dict) or pq.public_bytes(stored.get("public")) != bytes(
            key.public_key
        ):
            raise ValueError(
                "on-chain PQ binding did not match the derived public key byte-for-byte"
            )
        if kind == "evm":
            mirrored = await substrate.query("PqKeys", "PqKeyOf", [public_ss58])
            if (
                not isinstance(mirrored, dict)
                or mirrored.get("scheme") != stored.get("scheme")
                or pq.public_bytes(mirrored.get("public")) != bytes(key.public_key)
            ):
                raise ValueError("on-chain native PQ mirror did not match the H160 binding")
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
        bound = await substrate.query("PqKeys", "PqKeyOfH160", [address])
        mirrored = await substrate.query("PqKeys", "PqKeyOf", [mapped_ss58]) if bound else None
        return bound, mirrored, await substrate.query("PqKeys", "EcFrozen", [])

    bound, mirrored, frozen = app_ctx.run(fetch)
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
    active = public is not None and mirrored_matches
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
    app_ctx.output.detail(
        "EVM PQ migration status",
        {
            "address": address,
            "mapped_ss58": mapped_ss58,
            "bound": public is not None,
            "scheme": bound.get("scheme") if isinstance(bound, dict) else None,
            "pq_fingerprint": pq.fingerprint(public) if public is not None else None,
            "evm_enforcement": active,
            "frozen": frozen,
            "mirrored": mirrored_fields,
            "binding": binding_fields,
            "mirror_matches": mirrored_matches,
            "note": (
                "Ordinary Ethereum ECDSA transactions are refused; use PQ-signed evm_call."
                if active
                else (
                    "No active mirrored binding; ordinary Ethereum ECDSA transactions "
                    "remain available."
                )
            ),
        },
    )
