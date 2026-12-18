"""Seed-proof PQ migration and status for EVM addresses."""

from __future__ import annotations

from pathlib import Path
from typing import Optional

import typer

from ....seed_migration import h160_status, migrate_seed, submit_proof_package
from ...context import ctx_of
from ...globals import with_globals, with_tx_globals
from ._shared import PANEL_CHAIN


def register(app: typer.Typer) -> None:
    @app.command("migrate", rich_help_panel=PANEL_CHAIN)
    @with_tx_globals
    def migrate(
        ctx: typer.Context,
        address: Optional[str] = typer.Option(
            None, "--address", help="Expected 0x EVM address (omit when using --proof-in)."
        ),
        migration_type: str = typer.Option(
            "hashed-sr25519",
            "--type",
            help=(
                "V1 rotating scheme (hashed-sr25519 [default], hashed-ed25519; active during "
                "EC freeze) or commitment scheme (ml-dsa-65, p384-rolling)."
            ),
        ),
        derivation_path: str = typer.Option(
            "m/44'/60'/0'/0/0", "--derivation-path", help="BIP32 path (maximum depth 8)."
        ),
        pq_wallet_name: Optional[str] = typer.Option(
            None,
            "--pq-wallet-name",
            "--pq-wallet.name",
            help="Name for the encrypted PQ wallet (omit when using --proof-in).",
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
                "Read an optional BIP39 passphrase from the next stdin line "
                "(with --mnemonic-stdin)."
            ),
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
                "Submit a previously generated offline EVM proof JSON from an "
                "online machine without secrets."
            ),
        ),
        overwrite: bool = typer.Option(False, "--overwrite", help="Replace an existing PQ wallet."),
    ):
        """Migrate an EVM H160 in place via ZK seed proof; enforcement is ACTIVE when mirrored."""
        app_ctx = ctx_of(ctx)
        if not isinstance(passphrase_stdin, bool):
            passphrase_stdin = bool(passphrase_stdin.default)
        if isinstance(genesis_hash, typer.models.OptionInfo):
            genesis_hash = genesis_hash.default
        if isinstance(proof_out, typer.models.OptionInfo):
            proof_out = proof_out.default
        if isinstance(proof_in, typer.models.OptionInfo):
            proof_in = proof_in.default
        if proof_in is not None:
            if (
                proof_out is not None
                or genesis_hash is not None
                or mnemonic_stdin
                or passphrase_stdin
            ):
                app_ctx.output.error(
                    "--proof-in cannot be combined with --proof-out, --genesis-hash, "
                    "--mnemonic-stdin, or --passphrase-stdin"
                )
                raise typer.Exit(2)
            submit_proof_package(app_ctx, proof_path=proof_in, expected_kind="evm")
            return
        if address is None:
            app_ctx.output.error("--address is required")
            raise typer.Exit(2)
        if pq_wallet_name is None:
            app_ctx.output.error("--pq-wallet-name is required")
            raise typer.Exit(2)
        migrate_seed(
            app_ctx,
            kind="evm",
            address=address,
            derivation_path=derivation_path,
            pq_wallet_name=pq_wallet_name,
            mnemonic_stdin=mnemonic_stdin,
            passphrase_stdin=passphrase_stdin,
            migration_type=migration_type,
            overwrite=overwrite,
            genesis_hash=genesis_hash,
            proof_out=proof_out,
            unlock_options={
                "password_file": app_ctx.wallet_password_file,
                "macos_prompt": app_ctx.macos_password,
                "keychain": app_ctx.keychain_password,
            },
        )

    @app.command("pq-status", rich_help_panel=PANEL_CHAIN)
    @with_globals
    def pq_status(
        ctx: typer.Context,
        address: str = typer.Option(..., "--address", help="0x EVM address to inspect."),
    ):
        """Show whether mirrored H160/native bindings make PQ enforcement ACTIVE."""
        h160_status(ctx_of(ctx), address)
