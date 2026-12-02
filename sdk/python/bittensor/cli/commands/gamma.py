"""`btcli gamma`: gamma minting, deposits, balances and transfers, and spending."""

from __future__ import annotations

import asyncio
from decimal import Decimal
from typing import Optional

import typer

from ...settings import guide_docs_url, query_docs_url
from ..context import AppContext, address_cli_name, ctx_of, ss58_param_help
from ..globals import with_globals
from ..tx import intent_command

app = typer.Typer(
    no_args_is_help=True,
    help=f"Gamma: dollar-valued service credits.\n\nGuide: {guide_docs_url('gamma')}",
)


def _hotkey_option(help: Optional[str]):
    """A required hotkey option, which never falls back to the wallet's hotkey."""
    return typer.Option(
        ...,
        address_cli_name("hotkey_ss58"),
        help=f"{help} {ss58_param_help('hotkey_ss58', wallet_default=False)}",
    )


def _gamma(value: Optional[str]) -> str:
    return "no cap" if value is None else f"{Decimal(value):,f} gamma"


@app.command(
    "show",
    help="Show the gamma deposit at a hotkey on a subnet.\n\n"
    f"Docs: {query_docs_url('gamma_deposit')}",
)
@with_globals
def show_deposit(
    ctx: typer.Context,
    netuid: int = typer.Option(..., "--netuid", help="Subnet of the deposit."),
    hotkey: str = _hotkey_option("Hotkey of the deposit."),
):
    app_ctx: AppContext = ctx_of(ctx)
    hotkey_ss58 = app_ctx.resolve_address("hotkey_ss58", hotkey)

    async def _op(client):
        return await client.read("gamma_deposit", netuid=netuid, hotkey_ss58=hotkey_ss58)

    deposit = app_ctx.run(_op)
    if deposit is None:
        app_ctx.output.error(
            f"no gamma deposit at {hotkey_ss58} on netuid {netuid}",
            help="list a coldkey's deposits with `btcli gamma list`",
        )
        raise typer.Exit(1)
    app_ctx.output.detail(
        f"gamma deposit on netuid {netuid}",
        {
            "hotkey": deposit["hotkey"],
            "coldkey": deposit["coldkey"],
            "balance": _gamma(deposit["balance_gamma"]),
            "daily spend cap": _gamma(deposit["daily_spend_cap_gamma"]),
            "spendable": _gamma(deposit["spendable_gamma"]),
        },
        deposit,
    )


@app.command(
    "list",
    help="List every gamma deposit and balance of a coldkey, on every subnet. With --json it "
    "lists only the deposits; `btcli query gamma-balances` lists the balances.\n\n"
    f"Docs: {query_docs_url('gamma_deposits')}",
)
@with_globals
def list_deposits(
    ctx: typer.Context,
    coldkey_ss58: Optional[str] = typer.Option(
        None,
        address_cli_name("coldkey_ss58"),
        help=f"Coldkey owning the deposits and balances. {ss58_param_help('coldkey_ss58')}",
    ),
):
    app_ctx: AppContext = ctx_of(ctx)
    coldkey = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)
    out = app_ctx.output

    async def _op(client):
        if out.json_mode:
            return await client.read("gamma_deposits", coldkey_ss58=coldkey), []
        view = await client.at()
        return await asyncio.gather(
            view.read("gamma_deposits", coldkey_ss58=coldkey),
            view.read("gamma_balances", coldkey_ss58=coldkey),
        )

    deposits, balances = app_ctx.run(_op)
    rows = [
        [
            d["netuid"],
            d["hotkey"],
            _gamma(d["balance_gamma"]),
            _gamma(d["daily_spend_cap_gamma"]),
            _gamma(d["spendable_gamma"]),
        ]
        for d in deposits
    ]
    out.columns(
        "gamma deposits",
        ["netuid", "hotkey", "balance", "daily spend cap", "spendable"],
        rows,
        deposits,
        right_align={0, 2, 3, 4},
    )
    if balances:
        out.columns(
            "gamma balances (on no hotkey)",
            ["netuid", "balance"],
            [[b["netuid"], _gamma(b["balance_gamma"])] for b in balances],
            balances,
            right_align={0, 1},
        )
        out.message(
            "a balance is spent once moved to a deposit: "
            "`btcli gamma deposit --netuid N --hotkey HOTKEY --all`"
        )


# The deposit's calls are the generated intent commands (`tx mint-gamma`
# etc.), mounted as `btcli stake` mounts its verbs, so both spellings stay in sync.
for _alias, _op in (
    ("mint", "mint_gamma"),
    ("mint-with-stake", "mint_gamma_with_stake"),
    ("move", "move_gamma"),
    ("close", "close_gamma_deposit"),
    ("set-cap", "set_gamma_deposit_daily_spend_cap"),
    ("spend", "spend_gamma"),
    ("deposit", "deposit_gamma"),
    ("withdraw", "withdraw_gamma"),
    ("transfer", "transfer_gamma"),
):
    app.command(_alias)(intent_command(_op))
