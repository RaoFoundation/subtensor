"""`btcli lending`: shorts, borrows and buying longs on subnet alpha."""

from __future__ import annotations

import asyncio
from datetime import timedelta
from typing import Any, Optional

import typer

from ...result import ChainError
from ...settings import tx_docs_url
from ...timelock import format_duration
from ..context import AppContext, address_cli_name, ctx_of, ss58_param_help
from ..globals import with_globals
from ..tx import intent_command

app = typer.Typer(
    no_args_is_help=True,
    help=(
        "Lending: short a subnet's alpha, borrow TAO against your stake, or buy "
        "alpha with borrowed TAO.\n\n"
        "A short borrows alpha and sells it for TAO: it gains when the alpha price "
        "falls. A borrow locks alpha from your stake and pays you TAO from the subnet "
        "pool. A long locks alpha too, and the chain spends the borrowed TAO on more "
        "alpha and locks it: it gains alpha when the price rises. All three pay "
        "interest, take no top-up, and end after a fixed number of blocks.\n\n"
        "You name the size. The command reads the chain's quote and fills in the "
        "collateral. It locks a cushion on top of what the cover needs now, so that "
        "a move of the pool within --rate-tolerance (5% unless you set it) between "
        "the quote and the open does not fail the open. --collateral locks an "
        "amount of your own, with no cushion.\n\n"
        "A short names the alpha to sell. The command prints the TAO collateral "
        "it locks and the least the cover needs now:\n\n"
        "btcli lending short open --netuid 1 --alpha 1\n"
        "btcli lending short close --netuid 1\n\n"
        "A borrow locks alpha and walks away with the TAO. Name the alpha to lock, "
        "or the TAO to borrow:\n\n"
        "btcli lending borrow open --netuid 1 --alpha 500 --hotkey HK\n"
        "btcli lending borrow open --netuid 1 --tao 10 --hotkey HK\n"
        "btcli lending borrow close --netuid 1\n\n"
        "A long buys alpha with borrowed TAO and keeps it locked. Name the alpha to "
        "lock, or the TAO to borrow:\n\n"
        "btcli lending long open --netuid 1 --alpha 500 --hotkey HK\n"
        "btcli lending long open --netuid 1 --tao 10 --hotkey HK\n"
        "btcli lending long close --netuid 1\n\n"
        f"Docs: {tx_docs_url('open_short')}"
    ),
)

PANEL_VIEW = "Market & positions"
PANEL_SHORTS = "Shorts"
PANEL_BORROW = "Borrow"
PANEL_LONGS = "Longs"
PANEL_ROOT = "Root (chain sudo)"

_BPS_PER_UNIT = 10_000


def _percent(bps: int) -> str:
    return f"{bps / 100:,.2f}%"


def _yearly(bps: int) -> str:
    return f"{_percent(bps)} a year"


def _times(bps: int) -> str:
    return f"{bps / _BPS_PER_UNIT:,.2f} times ({bps:,} bps)"


def _duration(blocks: int, seconds_per_block: float) -> str:
    """The time a number of blocks takes, in its two largest units (`6d 23h`)."""
    parts = format_duration(timedelta(seconds=blocks * seconds_per_block)).split()
    return " ".join(parts[:2])


def _blocks(blocks: int, seconds_per_block: float) -> str:
    """A number of blocks with the time it takes."""
    return f"{blocks:,} blocks ({_duration(blocks, seconds_per_block)})"


def _at_block(block: int, now: int, seconds_per_block: float) -> str:
    """A block number with the time until it."""
    if block <= now:
        return f"block {block:,} (due)"
    return f"block {block:,} (in {_duration(block - now, seconds_per_block)})"


def _by_block(block: int, now: int, seconds_per_block: float) -> str:
    """The last block of a window in which the chain acts at a random block."""
    if block <= now:
        return "a random block, any block now"
    return (
        f"a random block, at the latest block {block:,} "
        f"(in {_duration(block - now, seconds_per_block)})"
    )


def _end_window(position: dict, now: int, seconds_per_block: float) -> str:
    """The window in which the chain ends a position: a random block of it."""
    start, last = position["ends_from"], position["ends_by"]
    if now < start:
        return (
            f"a random block from {start:,} to {last:,} "
            f"(the window starts in {_duration(start - now, seconds_per_block)})"
        )
    return _by_block(last, now, seconds_per_block)


def _short_end(short: dict, now: int, seconds_per_block: float) -> str:
    """The end window of a short, or that the chain could not close it in its window."""
    if short["overdue"]:
        return "overdue: the chain could not close it and tries again at each charge"
    return _end_window(short, now, seconds_per_block)


def _switch(enabled: bool) -> str:
    return "on" if enabled else "off"


def _open_status(enabled: bool, market: dict, side: str) -> str:
    """Whether a position of `side` can open on the market now, and why not."""
    if market["is_dissolving"]:
        return "closed: the subnet is being dissolved"
    if not market["in_emission_set"]:
        return "closed: the chain does not emit to this subnet"
    if not enabled:
        return f"closed: {side} are switched off"
    return "open"


def _coldkey_option():
    return typer.Option(
        None,
        address_cli_name("coldkey_ss58"),
        help=f"Coldkey holding the positions. {ss58_param_help('coldkey_ss58')}",
    )


@app.command("market", rich_help_panel=PANEL_VIEW)
@with_globals
def show_market(
    ctx: typer.Context,
    netuid: int = typer.Option(..., "--netuid", help="Subnet to show."),
):
    """Show a subnet's lending market: whether positions can open, the rates, and the room.

    The room is what one more position can add under the cap of its side.
    Borrows and longs share one cap. With --json it prints the `lending_market`
    read and the three switches.
    """
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        view = await client.at()
        return await asyncio.gather(
            view.read("lending_market", netuid=netuid), view.read("lending_params")
        )

    market, params = app_ctx.run(_op)
    if market is None:
        app_ctx.output.error(f"netuid {netuid} does not exist")
        raise typer.Exit(1)
    short_cap = _percent(params["short"]["max_short_share_bps"])
    long_cap = _percent(params["long"]["max_long_share_bps"])
    app_ctx.output.detail(
        f"lending market on netuid {netuid}",
        {
            "pool": f"{market['pool_tao']} and {market['pool_alpha']}",
            "price": f"{market['spot_price']:,.6f} TAO per alpha",
            "staker yield": _yearly(market["staker_yield_bps"]),
            "smallest position": str(params["lending"]["min_notional_tao"]),
            "shorts": {
                "new shorts": _open_status(params["shorting_enabled"], market, "shorts"),
                "base rate": _yearly(market["short_base_rate_bps"]),
                "alpha owed": str(market["short_alpha_owed"]),
                "proceeds": str(market["short_proceeds_tao"]),
                "room": f"{market['short_room_tao']} of proceeds (cap: {short_cap} of the pool)",
            },
            "borrows and longs": {
                "new borrows": _open_status(params["longing_enabled"], market, "borrows"),
                "new longs": _open_status(params["buy_longing_enabled"], market, "longs"),
                "base rate": _yearly(market["long_base_rate_bps"]),
                "borrowed": str(market["long_borrowed_tao"]),
                "room": f"{market['long_room_tao']} to borrow (cap: {long_cap} of the pool)",
            },
        },
        {
            **market,
            "shorting_enabled": params["shorting_enabled"],
            "longing_enabled": params["longing_enabled"],
            "buy_longing_enabled": params["buy_longing_enabled"],
        },
    )


def _interest_fields(group: dict, seconds_per_block: float) -> dict[str, Any]:
    return {
        "smallest position": str(group["min_notional_tao"]),
        "base rate": _yearly(group["apr_bps"]),
        "margin over staker yield": f"{group['yield_margin_bps'] / 100:,.2f} points",
        "highest rate": _yearly(group["rate_cap_bps"]),
        "charge interval": _blocks(group["charge_interval_blocks"], seconds_per_block),
    }


@app.command("params", rich_help_panel=PANEL_VIEW)
@with_globals
def show_params(ctx: typer.Context):
    """Show the three switches and every lending parameter in force.

    With --json it prints the `lending_params` read: rates and shares in basis
    points, durations in blocks.
    """
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        view = await client.at()
        return await asyncio.gather(view.read("lending_params"), view.read("block_time"))

    params, seconds = app_ctx.run(_op)
    short, long = params["short"], params["long"]
    fields: dict[str, Any] = {
        "new shorts": _switch(params["shorting_enabled"]),
        "new borrows": _switch(params["longing_enabled"]),
        "new longs": _switch(params["buy_longing_enabled"]),
        "shorts": {
            "cover": _times(short["cover_bps"]),
            "cap": f"{_percent(short['max_short_share_bps'])} of the pool TAO",
            "longest duration": _blocks(short["max_short_duration_blocks"], seconds),
        },
        "borrows and longs": {
            "cover scale": _times(long["dump_cover_bps"]) if long["dump_cover_bps"] else "off",
            "cap": f"{_percent(long['max_long_share_bps'])} of the pool TAO",
            "longest duration": _blocks(long["max_long_duration_blocks"], seconds),
        },
        "interest and size": _interest_fields(params["lending"], seconds),
    }
    fields["work in one block"] = {
        "interest charges": f"{params['budgets']['max_charges_per_block']:,}",
        "expiries": f"{params['budgets']['max_expiries_per_block']:,}",
    }
    app_ctx.output.detail("lending parameters", fields, params)


@app.command("positions", rich_help_panel=PANEL_VIEW)
@with_globals
def list_positions(ctx: typer.Context, coldkey_ss58: Optional[str] = _coldkey_option()):
    """List every short, borrow and long of a coldkey, on every subnet.

    `borrowed` is the alpha a short owes, or the TAO a borrow or a long owes.
    `collateral` is the TAO a short locked, or the alpha a borrow or a long has
    locked, as it is now.
    """
    app_ctx: AppContext = ctx_of(ctx)
    coldkey = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)

    async def _op(client):
        view = await client.at()
        shorts, borrows, longs, seconds = await asyncio.gather(
            view.read("short_positions", coldkey_ss58=coldkey),
            view.read("long_positions", coldkey_ss58=coldkey),
            view.read("buy_long_positions", coldkey_ss58=coldkey),
            view.read("block_time"),
        )
        return view.block, shorts, borrows, longs, seconds

    now, shorts, borrows, longs, seconds = app_ctx.run(_op)
    rows = [
        [
            "short",
            short["netuid"],
            str(short["amount_alpha"]),
            str(short["collateral_tao"]),
            _yearly(short["rate_bps"]),
            _short_end(short, now, seconds),
        ]
        for short in shorts
    ] + [
        [
            side,
            long["netuid"],
            str(long["amount_tao"]),
            str(long["collateral_alpha"]),
            _yearly(long["rate_bps"]),
            _end_window(long, now, seconds),
        ]
        for side, positions in (("borrow", borrows), ("long", longs))
        for long in positions
    ]
    app_ctx.output.columns(
        "lending positions",
        ["side", "netuid", "borrowed", "collateral", "rate", "ended by the chain"],
        rows,
        [{"side": "short", **short} for short in shorts]
        + [{"side": "borrow", **borrow} for borrow in borrows]
        + [{"side": "long", **long} for long in longs],
        right_align={1, 2, 3, 4},
    )
    if rows:
        app_ctx.output.message("what a close would do now: `btcli lending show --netuid N`")


async def _close_quote(view, read: str, **params: Any) -> Any:
    """A close quote, or the chain error that stops the close."""
    try:
        return await view.read(read, **params)
    except ChainError as error:
        return error


def _close_json(quote: Any) -> dict:
    if isinstance(quote, ChainError):
        return {"error": quote.name or str(quote)}
    return quote


def _short_fields(short: dict, close: Any, now: int, seconds: float) -> dict[str, Any]:
    if isinstance(close, ChainError):
        closing = f"not possible: {close.name or close}"
    else:
        closing = (
            f"interest {close['interest_tao']}, buy-back ~{close['buyback_cost_tao']}, "
            f"you get back ~{close['refund_tao']}"
        )
    return {
        "owes": f"{short['amount_alpha']}, worth {short['debt_value_tao']} now",
        "locked": (
            f"{short['collateral_tao']} of collateral and {short['proceeds_tao']} of proceeds"
        ),
        "rate": _yearly(short["rate_bps"]),
        "next charge": _by_block(short["charge_by"], now, seconds),
        "ended by the chain": _short_end(short, now, seconds),
        "a close now": closing,
    }


def _buy_long_fields(long: dict, close: Any, now: int, seconds: float) -> dict[str, Any]:
    if isinstance(close, ChainError):
        closing = f"not possible: {close.name or close}"
    else:
        closing = (
            f"~{close['repay_alpha_sold']} of locked alpha repays {close['repay_tao']}, "
            f"interest {close['interest_tao']}, "
            f"~{close['collateral_returned_alpha']} goes back to your stake"
        )
    return {
        "owes": str(long["amount_tao"]),
        "locked": (
            f"{long['collateral_alpha']} of alpha, worth {long['collateral_value_tao']} now"
        ),
        "stake hotkey": long["hotkey"],
        "rate": _yearly(long["rate_bps"]),
        "next charge": _by_block(long["charge_by"], now, seconds),
        "ended by the chain": _end_window(long, now, seconds),
        "a close now": closing,
    }


def _long_fields(long: dict, close: Any, now: int, seconds: float) -> dict[str, Any]:
    if isinstance(close, ChainError):
        closing = f"not possible: {close.name or close}"
    else:
        closing = (
            f"you repay {close['repay_tao']}, interest {close['interest_tao']}, "
            f"~{close['collateral_returned_alpha']} goes back to your stake"
        )
    return {
        "owes": str(long["amount_tao"]),
        "locked": (
            f"{long['collateral_alpha']} of collateral, worth {long['collateral_value_tao']} now"
        ),
        "stake hotkey": long["hotkey"],
        "rate": _yearly(long["rate_bps"]),
        "next charge": _by_block(long["charge_by"], now, seconds),
        "ended by the chain": _end_window(long, now, seconds),
        "a close now": closing,
    }


@app.command("show", rich_help_panel=PANEL_VIEW)
@with_globals
def show_position(
    ctx: typer.Context,
    netuid: int = typer.Option(..., "--netuid", help="Subnet of the positions."),
    coldkey_ss58: Optional[str] = _coldkey_option(),
):
    """Show a coldkey's short, borrow and long on a subnet, and what a close would do now.

    Interest is charged once in every charge window, at a random block that no
    one knows ahead of time. A position that is still open after the longest
    duration (7 days at launch) is ended by the chain at a random block of the
    next day. Close it yourself before that if you want your own price limit.
    The chain closes a short with no price bound, if its locked TAO can pay for
    the whole buy-back. If it cannot, the short stays open, is shown as overdue
    and pays the highest rate, and the chain tries the close again at each
    interest charge. A borrow or a long that the chain ends defaults.
    """
    app_ctx: AppContext = ctx_of(ctx)
    coldkey = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)

    position = {"netuid": netuid, "coldkey_ss58": coldkey}

    async def _op(client):
        view = await client.at()
        short, borrow, long, seconds = await asyncio.gather(
            view.read("short_position", **position),
            view.read("long_position", **position),
            view.read("buy_long_position", **position),
            view.read("block_time"),
        )
        close_short, close_borrow, close_long = await asyncio.gather(
            _close_quote(view, "quote_close_short", **position) if short else _none(),
            _close_quote(view, "quote_close_long", **position) if borrow else _none(),
            _close_quote(view, "quote_close_buy_long", **position) if long else _none(),
        )
        return view.block, short, borrow, long, close_short, close_borrow, close_long, seconds

    now, short, borrow, long, close_short, close_borrow, close_long, seconds = app_ctx.run(_op)
    out = app_ctx.output
    if short is None and borrow is None and long is None:
        out.error(
            f"{coldkey} has no short, no borrow and no long on netuid {netuid}",
            help="list a coldkey's positions with `btcli lending positions`",
        )
        raise typer.Exit(1)
    if out.json_mode:
        out.value(
            {
                "short": short and {**short, "close": _close_json(close_short)},
                "borrow": borrow and {**borrow, "close": _close_json(close_borrow)},
                "long": long and {**long, "close": _close_json(close_long)},
            }
        )
        return
    if short is not None:
        out.detail(f"short on netuid {netuid}", _short_fields(short, close_short, now, seconds))
    if borrow is not None:
        out.detail(f"borrow on netuid {netuid}", _long_fields(borrow, close_borrow, now, seconds))
    if long is not None:
        out.detail(f"long on netuid {netuid}", _buy_long_fields(long, close_long, now, seconds))


async def _none() -> None:
    return None


# The calls are the generated intent commands. `borrow` is the walk-away long: the
# chain calls are `open_long` and `close_long`. `long` is the buying long: the chain
# calls are `open_buy_long` and `close_buy_long`.
short_app = typer.Typer(
    no_args_is_help=True,
    help="Short a subnet's alpha. `open` names the alpha to sell.",
)
borrow_app = typer.Typer(
    no_args_is_help=True,
    help=(
        "Borrow TAO against alpha and keep the TAO. `open` names the alpha to lock, "
        "or the TAO to borrow. The chain calls are open_long and close_long."
    ),
)
long_app = typer.Typer(
    no_args_is_help=True,
    help=(
        "Buy alpha with borrowed TAO and keep it locked. `open` names the alpha to "
        "lock, or the TAO to borrow. The chain calls are open_buy_long and "
        "close_buy_long."
    ),
)
short_app.command("open")(intent_command("open_short"))
short_app.command("close")(intent_command("close_short"))
borrow_app.command("open")(intent_command("open_long"))
borrow_app.command("close")(intent_command("close_long"))
long_app.command("open")(intent_command("open_buy_long"))
long_app.command("close")(intent_command("close_buy_long"))
app.add_typer(short_app, name="short", rich_help_panel=PANEL_SHORTS)
app.add_typer(borrow_app, name="borrow", rich_help_panel=PANEL_BORROW)
app.add_typer(long_app, name="long", rich_help_panel=PANEL_LONGS)

for _alias, _op in (
    ("set-shorting-enabled", "set_shorting_enabled"),
    ("set-longing-enabled", "set_longing_enabled"),
    ("set-buy-longing-enabled", "set_buy_longing_enabled"),
    ("set-short-params", "set_short_params"),
    ("set-long-params", "set_long_params"),
    ("set-lending-params", "set_lending_params"),
    ("set-work-budgets", "set_lending_work_budgets"),
):
    app.command(_alias, rich_help_panel=PANEL_ROOT)(intent_command(_op))
