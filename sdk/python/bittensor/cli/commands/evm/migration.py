"""Seed-proof PQ migration and status for EVM addresses."""

from __future__ import annotations

import typer

from ....seed_migration import h160_status, migrate_seed
from ...context import ctx_of
from ...globals import with_globals, with_tx_globals
from ._shared import PANEL_CHAIN


def register(app: typer.Typer) -> None:
    @app.command("migrate", rich_help_panel=PANEL_CHAIN)
    @with_tx_globals
    def migrate(
        ctx: typer.Context,
        address: str = typer.Option(..., "--address", help="Expected 0x EVM address."),
        migration_type: str = typer.Option("ml-dsa-65", "--type"),
        derivation_path: str = typer.Option(
            "m/44'/60'/0'/0/0", "--derivation-path", help="BIP32 path (maximum depth 8)."
        ),
        pq_wallet_name: str = typer.Option(..., "--pq-wallet-name", "--pq-wallet.name"),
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
        overwrite: bool = typer.Option(False, "--overwrite", help="Replace an existing PQ wallet."),
    ):
        """Bind a seed-derived PQ key; enforcement is ACTIVE when the native binding mirrors it."""
        app_ctx = ctx_of(ctx)
        if not isinstance(passphrase_stdin, bool):
            passphrase_stdin = bool(passphrase_stdin.default)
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
