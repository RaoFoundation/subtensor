"""`btcli lending`: shorts, borrows and buying longs on subnet alpha."""

from __future__ import annotations

import asyncio
from datetime import timedelta
from typing import Any, Optional

import typer

from ...intents import REGISTRY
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
        "Before you open, see whether a subnet is open for lending, its rates and the "
        "room left, then look at your positions:\n\n"
        "btcli lending market --netuid 1\n"
        "btcli lending positions\n\n"
        "Every open and close shows what will happen, the amounts with their units, "
        "the fees and the signing key, and asks before it signs. A refused call "
        "prints a code such as LEND-E003, what happened, why, and the command to run "
        "next; `btcli explain LEND-E003` explains a code again.\n\n"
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
    """The end window of a short."""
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

    Shows the pool, the alpha price in TAO, whether new shorts, borrows and longs
    can open, their yearly interest rates, and how much room is left for new
    positions. The room is what one more position can add under the cap of its
    side; borrows and longs share one cap. With --json it prints the
    `lending_market` read and the three switches.

    Examples:

    btcli lending market --netuid 1
    btcli lending market --netuid 1 --json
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
            "pool reserves": f"{market['pool_tao']} and {market['pool_alpha']}",
            "alpha price": f"{market['spot_price']:,.6f} TAO per alpha",
            "short staker yield": _yearly(market["staker_yield_bps"]),
            "long staker yield": _yearly(market["long_staker_yield_bps"]),
            "smallest position": f"{params['lending']['min_notional_tao']} of value",
            "shorts": {
                "new shorts": _open_status(params["shorting_enabled"], market, "shorts"),
                "base interest rate": _yearly(market["short_base_rate_bps"]),
                "alpha owed by all shorts": str(market["short_alpha_owed"]),
                "TAO locked from their sales": str(market["short_proceeds_tao"]),
                "room for new shorts": (
                    f"{market['short_room_tao']} of sales (cap: {short_cap} of the pool TAO)"
                ),
            },
            "borrows and longs": {
                "new borrows": _open_status(params["longing_enabled"], market, "borrows"),
                "new longs": _open_status(params["buy_longing_enabled"], market, "longs"),
                "base interest rate": _yearly(market["long_base_rate_bps"]),
                "TAO lent out": str(market["long_borrowed_tao"]),
                "room for new loans": (
                    f"{market['long_room_tao']} to borrow (cap: {long_cap} of the pool TAO)"
                ),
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
        "smallest position": f"{group['min_notional_tao']} of value",
        "base interest rate": _yearly(group["apr_bps"]),
        "margin over staker yield": (
            f"{group['yield_margin_bps'] / 100:,.2f} percentage points a year"
        ),
        "highest interest rate": _yearly(group["rate_cap_bps"]),
        "interest charged every": _blocks(group["charge_interval_blocks"], seconds_per_block),
    }


@app.command("params", rich_help_panel=PANEL_VIEW)
@with_globals
def show_params(ctx: typer.Context):
    """Show the three switches and every lending parameter in force.

    Shows whether new shorts, borrows and longs can open anywhere, how much
    collateral each needs, the caps, the longest durations (in blocks, with the
    approximate time), and the interest settings. With --json it prints the
    `lending_params` read: rates and shares in basis points, durations in blocks.

    Examples:

    btcli lending params
    btcli lending params --json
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
            "funding of new shorts": (
                "lifted from the pool"
                if params.get("short_funding", "mint") == "lift"
                else "minted"
            ),
            "yield multiplier on root proportion": str(
                params.get("short_yield_per_root_proportion", 2)
            ),
            "collateral and sale TAO needed": f"{_times(short['cover_bps'])} the short's value",
            "cap on all shorts": f"{_percent(short['max_short_share_bps'])} of the pool TAO",
            "longest duration": _blocks(short["max_short_duration_blocks"], seconds),
        },
        "borrows and longs": {
            "yield multiplier on root proportion": str(
                params.get("long_yield_per_root_proportion", 2)
            ),
            "cover scale": _times(long["dump_cover_bps"]) if long["dump_cover_bps"] else "off",
            "cap on all loans": f"{_percent(long['max_long_share_bps'])} of the pool TAO",
            "longest duration": _blocks(long["max_long_duration_blocks"], seconds),
        },
        "interest and size": _interest_fields(params["lending"], seconds),
    }
    app_ctx.output.detail("lending parameters", fields, params)


@app.command("positions", rich_help_panel=PANEL_VIEW)
@with_globals
def list_positions(ctx: typer.Context, coldkey_ss58: Optional[str] = _coldkey_option()):
    """List every short, borrow and long of a coldkey, on every subnet.

    One row per position. `borrowed` is the alpha a short owes, or the TAO a
    borrow or a long owes. `collateral` is the TAO a short locked, or the alpha a
    borrow or a long has locked, as it is now. Without --coldkey it lists the
    positions of your wallet's coldkey.

    Examples:

    btcli lending positions
    btcli lending positions --json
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
            f"short ({short.get('kind', 'mint')})",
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
        ["side", "netuid", "owes", "locked collateral", "interest", "ended by the chain"],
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


def _not_possible(error: ChainError) -> str:
    """Why a close quote failed: the plain explanation and its code, when the
    error is a lending error, or the chain's name."""
    guide = error.lending_guide(lending_call=True)
    if guide is None:
        return f"not possible: {error.name or error}"
    return f"not possible ({guide.code} {guide.name}): {guide.what}"


def _close_json(quote: Any) -> dict:
    if isinstance(quote, ChainError):
        return {"error": quote.name or str(quote)}
    return quote


def _short_fields(short: dict, close: Any, now: int, seconds: float) -> dict[str, Any]:
    if isinstance(close, ChainError):
        closing = _not_possible(close)
    else:
        closing = (
            f"interest {close['interest_tao']}, buy-back ~{close['buyback_cost_tao']}, "
            f"you get back ~{close['refund_tao']}"
        )
    locked = f"{short['collateral_tao']} of collateral and {short['proceeds_tao']} of proceeds"
    if short.get("kind") == "lift":
        locked += f", and {short['lifted_tao']} lifted from the pool, which goes back to it"
    return {
        "kind": "lifted from the pool" if short.get("kind") == "lift" else "minted",
        "owes": f"{short['amount_alpha']}, worth {short['debt_value_tao']} now",
        "locked": locked,
        "interest rate": _yearly(short["rate_bps"]),
        "next charge": _by_block(short["charge_by"], now, seconds),
        "ended by the chain": _short_end(short, now, seconds),
        "a close now": closing,
    }


def _buy_long_fields(long: dict, close: Any, now: int, seconds: float) -> dict[str, Any]:
    if isinstance(close, ChainError):
        closing = _not_possible(close)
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
        "interest rate": _yearly(long["rate_bps"]),
        "next charge": _by_block(long["charge_by"], now, seconds),
        "ended by the chain": _end_window(long, now, seconds),
        "a close now": closing,
    }


def _long_fields(long: dict, close: Any, now: int, seconds: float) -> dict[str, Any]:
    if isinstance(close, ChainError):
        closing = _not_possible(close)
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
        "interest rate": _yearly(long["rate_bps"]),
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
    the whole buy-back. If it cannot, the short is force-settled in that same
    block as a default. A borrow or a long that the chain ends defaults.

    Examples:

    btcli lending show --netuid 1
    btcli lending show --netuid 1 --json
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
    help=(
        "Short a subnet's alpha. `open` names the alpha to sell.\n\n"
        "A short gains when the alpha price falls. It locks TAO from your free "
        "balance as collateral, pays interest from it, and closes by buying the "
        "alpha back.\n\n"
        "Examples:\n\n"
        "btcli lending short open --netuid 1 --alpha 10\n"
        "btcli lending show --netuid 1\n"
        "btcli lending short close --netuid 1"
    ),
)
borrow_app = typer.Typer(
    no_args_is_help=True,
    help=(
        "Borrow TAO against alpha and keep the TAO. `open` names the alpha to lock, "
        "or the TAO to borrow. The chain calls are open_long and close_long.\n\n"
        "The alpha comes from your stake on the hotkey you name and stays locked until "
        "you repay the TAO. Interest is paid by selling some of the locked alpha.\n\n"
        "Examples:\n\n"
        "btcli lending borrow open --netuid 1 --tao 10 --hotkey HOTKEY\n"
        "btcli lending show --netuid 1\n"
        "btcli lending borrow close --netuid 1"
    ),
)
long_app = typer.Typer(
    no_args_is_help=True,
    help=(
        "Buy alpha with borrowed TAO and keep it locked. `open` names the alpha to "
        "lock, or the TAO to borrow. The chain calls are open_buy_long and "
        "close_buy_long.\n\n"
        "A long gains alpha when the alpha price rises. The bought alpha and alpha "
        "from your stake stay locked until the long closes; closing sells some of it "
        "to repay the TAO.\n\n"
        "Examples:\n\n"
        "btcli lending long open --netuid 1 --tao 10 --hotkey HOTKEY\n"
        "btcli lending show --netuid 1\n"
        "btcli lending long close --netuid 1"
    ),
)


def _command_help(op: str, paragraph: str, examples: list[str], *, root: bool = False) -> str:
    """The --help of a lending call: a plain paragraph, copy-pasteable examples,
    where the technical description lives, and the docs page. The generated
    `btcli tx` command keeps the intent's full technical description."""
    parts = [paragraph, "Examples:\n\n" + "\n".join(examples)]
    if root:
        parts.append(
            "Requires: the chain sudo key. The call is submitted wrapped in Sudo.sudo; "
            "if root is a multisig, use the multisig flow (btcli multisig)."
        )
    parts.append(f"Technical details: btcli tx {op.replace('_', '-')} --help")
    parts.append(f"Docs: {tx_docs_url(op)}")
    return "\n\n".join(parts)


def _short_help(op: str) -> str:
    """The one-line summary a command lists under in its group's --help: the
    first line of the intent's description, as before."""
    return REGISTRY[op].describe().split("\n")[0]


_REVIEW = (
    "Before anything is signed, the command shows what will happen, the amounts, "
    "the fees and the signing key, and asks you to confirm (--yes skips the "
    "question; --dry-run only shows the review)."
)

# Plain help for each call, mounted over the intent's technical docstring.
_HELP = {
    "open_short": _command_help(
        "open_short",
        "Bet that a subnet's alpha price will fall. You name how much alpha to sell; "
        "the chain creates it, sells it into the subnet's pool, and locks the TAO from "
        "the sale together with TAO collateral taken from your free balance. You owe "
        "the alpha back. The command works out the collateral, with a 5% safety "
        "cushion unless you set --rate-tolerance or --collateral. Interest is taken "
        "from the collateral, and the chain closes the short by itself after its "
        f"longest duration. {_REVIEW}",
        [
            "btcli lending short open --netuid 1 --alpha 10",
            "btcli lending short open --netuid 1 --alpha 10 --rate-tolerance 0.1",
            "btcli lending short open --netuid 1 --alpha 10 --collateral 40",
        ],
    ),
    "close_short": _command_help(
        "close_short",
        "Close your short on a subnet. The locked TAO buys back the alpha you owe and "
        "pays the interest, and the rest returns to your free balance. The close "
        "fails rather than pay more than --rate-tolerance (5% unless you set it) "
        "above the quote for the buy-back. See what a close would do first with "
        f"`btcli lending show`. {_REVIEW}",
        [
            "btcli lending show --netuid 1",
            "btcli lending short close --netuid 1",
            "btcli lending short close --netuid 1 --rate-tolerance 0.1",
        ],
    ),
    "open_long": _command_help(
        "open_long",
        "Borrow TAO against the alpha you have staked on a subnet, and keep the TAO. "
        "Name the alpha to lock (--alpha) or the TAO to borrow (--tao), and the "
        "hotkey your stake is on (--hotkey, an ss58 address or an address-book "
        "name). The command works out the other amount with a 5% safety cushion "
        "unless you set --rate-tolerance or --collateral. Interest is paid by selling "
        "some of the locked alpha. Close it by repaying the TAO to unlock the alpha; "
        "the chain ends it by itself after its longest duration. The chain calls "
        f"this a long (open_long). {_REVIEW}",
        [
            "btcli lending borrow open --netuid 1 --tao 10 --hotkey HOTKEY",
            "btcli lending borrow open --netuid 1 --alpha 500 --hotkey HOTKEY",
            "btcli lending borrow open --netuid 1 --tao 10 --collateral 600 --hotkey HOTKEY",
        ],
    ),
    "close_long": _command_help(
        "close_long",
        "Close your borrow on a subnet: repay the borrowed TAO from your free balance "
        "and get the locked alpha back on your stake, less the alpha sold to pay the "
        f"interest. See what a close would do first with `btcli lending show`. {_REVIEW}",
        [
            "btcli lending show --netuid 1",
            "btcli lending borrow close --netuid 1",
        ],
    ),
    "open_buy_long": _command_help(
        "open_buy_long",
        "Bet that a subnet's alpha price will rise. The pool lends you TAO, which "
        "buys more alpha; that alpha and alpha from your stake stay locked until the "
        "long closes. Name the alpha to lock (--alpha) or the TAO to borrow (--tao), "
        "and the hotkey your stake is on (--hotkey). The buy fails rather than return "
        "more than --rate-tolerance (5% unless you set it) less alpha than quoted. "
        "Interest is paid by selling some of the locked alpha, and the chain ends the "
        f"long by itself after its longest duration. {_REVIEW}",
        [
            "btcli lending long open --netuid 1 --tao 10 --hotkey HOTKEY",
            "btcli lending long open --netuid 1 --alpha 500 --hotkey HOTKEY",
        ],
    ),
    "close_buy_long": _command_help(
        "close_buy_long",
        "Close your long on a subnet. The chain sells some of the locked alpha to "
        "repay the borrowed TAO and the interest, and the rest goes back to your "
        "stake. Nothing is taken from your free balance. See what a close would do "
        f"first with `btcli lending show`. {_REVIEW}",
        [
            "btcli lending show --netuid 1",
            "btcli lending long close --netuid 1",
        ],
    ),
}

short_app.command("open", help=_HELP["open_short"], short_help=_short_help("open_short"))(
    intent_command("open_short")
)
short_app.command(
    "open-with-root-stake",
    help=_HELP.get(
        "open_short_with_root_stake",
        "Open a short whose collateral locks your root stake on a hotkey "
        "(stake stays staked and keeps earning dividends).",
    ),
    short_help="Open a short with root-stake collateral",
)(intent_command("open_short_with_root_stake"))
short_app.command("close", help=_HELP["close_short"], short_help=_short_help("close_short"))(
    intent_command("close_short")
)
borrow_app.command("open", help=_HELP["open_long"], short_help=_short_help("open_long"))(
    intent_command("open_long")
)
borrow_app.command("close", help=_HELP["close_long"], short_help=_short_help("close_long"))(
    intent_command("close_long")
)
long_app.command("open", help=_HELP["open_buy_long"], short_help=_short_help("open_buy_long"))(
    intent_command("open_buy_long")
)
long_app.command("close", help=_HELP["close_buy_long"], short_help=_short_help("close_buy_long"))(
    intent_command("close_buy_long")
)
app.add_typer(short_app, name="short", rich_help_panel=PANEL_SHORTS)
app.add_typer(borrow_app, name="borrow", rich_help_panel=PANEL_BORROW)
app.add_typer(long_app, name="long", rich_help_panel=PANEL_LONGS)

_ROOT_HELP = {
    "set_shorting_enabled": (
        "Turn the opening of new shorts on or off for the whole network. Shorts that "
        "are already open are not affected: they can still be closed.",
        [
            "btcli lending set-shorting-enabled --enabled",
            "btcli lending set-shorting-enabled --no-enabled",
        ],
    ),
    "set_longing_enabled": (
        "Turn the opening of new borrows on or off for the whole network. Borrows that "
        "are already open are not affected: they can still be closed.",
        [
            "btcli lending set-longing-enabled --enabled",
            "btcli lending set-longing-enabled --no-enabled",
        ],
    ),
    "set_buy_longing_enabled": (
        "Turn the opening of new longs on or off for the whole network. Longs that are "
        "already open are not affected: they can still be closed.",
        [
            "btcli lending set-buy-longing-enabled --enabled",
            "btcli lending set-buy-longing-enabled --no-enabled",
        ],
    ),
    "set_short_funding": (
        "Choose how new shorts are funded. A lift short (the default) takes its alpha "
        "and the matching TAO out of the subnet pool and puts both back when it closes, "
        "so it creates no alpha; a mint short creates its alpha and burns it when it "
        "closes. Shorts that are already open keep their kind.",
        [
            "btcli lending params",
            "btcli lending set-short-funding --kind mint",
            "btcli lending set-short-funding --kind lift",
        ],
    ),
    "set_short_yield_per_root_proportion": (
        "Set the short-side multiplier on root proportion for the short staker yield. "
        "Short base rate is min(short cap, max(short APR, X_short × root proportion)). "
        "Default is 2.",
        [
            "btcli lending params",
            "btcli lending set-short-yield-per-root-proportion --multiplier 2",
        ],
    ),
    "set_long_yield_per_root_proportion": (
        "Set the long-side multiplier on root proportion for the long staker yield. "
        "Long base rate is min(long cap, max(long APR, X_long × root proportion)). "
        "Default is 2.",
        [
            "btcli lending params",
            "btcli lending set-long-yield-per-root-proportion --multiplier 2",
        ],
    ),
    "set_short_params": (
        "Change the settings of shorts: how much collateral a short must lock (cover, "
        "in basis points; 10,000 = 1 times), the share of a pool all shorts may take, "
        "and the longest duration in blocks. Settings you leave out keep their value; "
        "see the values in force with `btcli lending params`.",
        [
            "btcli lending params",
            "btcli lending set-short-params --max-short-duration-blocks 50400",
        ],
    ),
    "set_long_params": (
        "Change the settings of borrows and longs: the cover scale (in basis points), "
        "the share of a pool they may borrow, and the longest duration in blocks. "
        "Settings you leave out keep their value; see the values in force with "
        "`btcli lending params`.",
        [
            "btcli lending params",
            "btcli lending set-long-params --max-long-duration-blocks 50400",
        ],
    ),
    "set_lending_params": (
        "Change the interest and size settings that shorts, borrows and longs share: "
        "the smallest position (TAO), the base yearly rate, the margin over the "
        "stakers' yield, the highest rate (all in basis points; 100 = 1%), and the "
        "blocks between interest charges. Settings you leave out keep their value; "
        "see the values in force with `btcli lending params`.",
        [
            "btcli lending params",
            "btcli lending set-lending-params --apr-bps 2000",
        ],
    ),
}

for _alias, _op in (
    ("set-shorting-enabled", "set_shorting_enabled"),
    ("set-longing-enabled", "set_longing_enabled"),
    ("set-buy-longing-enabled", "set_buy_longing_enabled"),
    ("set-short-funding", "set_short_funding"),
    ("set-short-yield-per-root-proportion", "set_short_yield_per_root_proportion"),
    ("set-long-yield-per-root-proportion", "set_long_yield_per_root_proportion"),
    ("set-short-params", "set_short_params"),
    ("set-long-params", "set_long_params"),
    ("set-lending-params", "set_lending_params"),
):
    _paragraph, _examples = _ROOT_HELP[_op]
    app.command(
        _alias,
        rich_help_panel=PANEL_ROOT,
        help=_command_help(_op, _paragraph, _examples, root=True),
        short_help=_short_help(_op),
    )(intent_command(_op))
