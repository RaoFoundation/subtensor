"""Prompts of the lending commands: the collateral prompt shows what the position needs.

The least collateral of a short or a long depends on the pool at that moment, so
a user cannot know it before typing the command. When the collateral option is
omitted on a terminal, these flows read the quote first, show the least
collateral, and offer it with a margin as the answer that Enter accepts.
"""

from __future__ import annotations

from dataclasses import replace
from decimal import ROUND_UP, Decimal, InvalidOperation

import typer
from rich.console import Console

from ..balance import Balance
from .context import AppContext
from .output import prompt_hint
from .prompt import PromptSpec, ask

# The collateral offered is this far above the least collateral: the cover moves
# with the pool between the prompt and the block that includes the open.
COLLATERAL_MARGIN = Decimal("0.05")

_ENTER_HINT = f"Enter locks the minimum plus {COLLATERAL_MARGIN:.0%}"
_SIGNIFICANT_DIGITS = 4
_RAO_EXPONENT = -9


def suggested_collateral(minimum: Balance) -> str:
    """The least collateral plus the margin, rounded up to four significant digits."""
    value = minimum.decimal * (1 + COLLATERAL_MARGIN)
    if value <= 0:
        return "0"
    exponent = max(value.adjusted() - (_SIGNIFICANT_DIGITS - 1), _RAO_EXPONENT)
    return format(value.quantize(Decimal(1).scaleb(exponent), rounding=ROUND_UP), "f")


def _is_amount(value: object) -> bool:
    """Whether an option value is a usable amount; the command reports a bad one itself."""
    try:
        amount = Decimal(str(value))
    except InvalidOperation:
        return False
    return amount.is_finite() and amount > 0


def _ask(console: Console, app_ctx: AppContext, spec: PromptSpec, kwargs: dict) -> list[str]:
    value, raw = ask(console, app_ctx, replace(spec, custom=None))
    kwargs[spec.field] = value
    return [spec.flag, raw]


def with_short_cover(spec: PromptSpec) -> PromptSpec:
    """Wrap the collateral prompt of `open-short` so it leads with the quote."""

    def _flow(console: Console, app_ctx: AppContext, kwargs: dict) -> list[str]:
        netuid, amount = kwargs.get("netuid"), kwargs.get("amount_alpha")
        if netuid is None or not _is_amount(amount):
            return _ask(console, app_ctx, spec, kwargs)
        with app_ctx.output.activity("reading the cover…"):
            quote = app_ctx.run(
                lambda client: client.read(
                    "quote_open_short", netuid=int(netuid), amount_alpha=str(amount)
                )
            )
        minimum = quote["min_collateral_tao"]
        console.print(
            prompt_hint(
                f"the sale would pay ~{quote['proceeds_tao']}; the least collateral "
                f"that meets the cover now is {minimum}"
            )
        )
        console.print(prompt_hint(f"the cover moves with the price: {_ENTER_HINT}"))
        return _ask(console, app_ctx, replace(spec, default=suggested_collateral(minimum)), kwargs)

    return replace(spec, custom=_flow)


def with_long_cover(spec: PromptSpec) -> PromptSpec:
    """Wrap the collateral prompt of `open-long` so it leads with the quote."""

    def _flow(console: Console, app_ctx: AppContext, kwargs: dict) -> list[str]:
        netuid, amount = kwargs.get("netuid"), kwargs.get("amount_tao")
        if netuid is None or not _is_amount(amount):
            return _ask(console, app_ctx, spec, kwargs)
        with app_ctx.output.activity("reading the cover…"):
            quote = app_ctx.run(
                lambda client: client.read(
                    "quote_open_long", netuid=int(netuid), amount_tao=str(amount)
                )
            )
        minimum = quote["min_collateral_alpha"]
        if minimum is None:
            app_ctx.output.error(
                f"no collateral covers a loan of {quote['amount_tao']} on netuid {netuid} now",
                help="borrow less",
            )
            raise typer.Exit(1)
        if minimum.rao == 0:
            console.print(prompt_hint("the cover check is off: any collateral opens this long"))
            return _ask(console, app_ctx, spec, kwargs)
        console.print(prompt_hint(f"the least collateral that meets the cover now is {minimum}"))
        console.print(prompt_hint(f"the cover moves with the pool: {_ENTER_HINT}"))
        return _ask(console, app_ctx, replace(spec, default=suggested_collateral(minimum)), kwargs)

    return replace(spec, custom=_flow)
