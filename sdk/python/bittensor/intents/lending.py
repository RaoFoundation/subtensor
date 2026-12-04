"""Lending intents: open and close shorts and longs.

The root switches and parameters are in ``lending_admin``.
"""

from __future__ import annotations

import asyncio
import math
from dataclasses import dataclass, field
from functools import partial
from typing import Any, Optional

from .._generated import calls
from .._generated.runtime_apis import LendingRuntimeApi, StakeInfoRuntimeApi
from .._pinned import compose_pinned_call
from .._transport.errors import RuntimeApiNotFound
from ..balance import Balance
from ..hyperparams import U64_MAX
from ..reads.lending import NO_LENDING, quote_or_raise
from ..result import BittensorError
from ._money import UNBOUNDED, Money, Spend, alpha_amount, tao_amount
from .base import Intent, IntentPreflight
from .registry import register
from .staking import DEFAULT_RATE_TOLERANCE, _check_rate_tolerance

SHORT_NETUID_HELP = "Subnet whose alpha the short borrows and sells."
LONG_NETUID_HELP = "Subnet whose pool the long borrows TAO from."
SHORT_TOLERANCE_HELP = (
    "Most the sale may pay below the quote, as a fraction (0.05 = 5%). "
    "The open fails with `SlippageExceeded` instead of selling for less."
)
CLOSE_TOLERANCE_HELP = (
    "Most the buy-back may cost above the quote, as a fraction (0.05 = 5%). "
    "The close fails with `SlippageExceeded` instead of paying more."
)


async def lending_runtime_call(substrate, method: tuple, params: list) -> Any:
    """One `LendingRuntimeApi` call; a runtime without the pallet says so."""
    try:
        return await substrate.runtime_call(*method, params)
    except RuntimeApiNotFound:
        raise BittensorError(NO_LENDING) from None


async def _quote(substrate, method: tuple, params: list) -> dict:
    """A quote, or the chain error that stops the operation it quotes."""
    return quote_or_raise(await lending_runtime_call(substrate, method, params))


async def _free_rao(substrate, coldkey_ss58: str) -> int:
    account = await substrate.query("System", "Account", [coldkey_ss58])
    return int(((account or {}).get("data") or {}).get("free") or 0)


async def _staked_rao(substrate, hotkey_ss58: str, coldkey_ss58: str, netuid: int) -> int:
    """The alpha a coldkey has staked on a hotkey on a subnet, in rao."""
    info = await substrate.runtime_call(
        *StakeInfoRuntimeApi.get_stake_info_for_hotkey_coldkey_netuid,
        [hotkey_ss58, coldkey_ss58, netuid],
    )
    return 0 if info is None else int(info.get("stake") or 0)


async def _base_rate_bps(substrate, netuid: int, side: str) -> Optional[int]:
    """The yearly base rate of a side on a subnet, or None when it cannot be read."""
    market = await lending_runtime_call(substrate, LendingRuntimeApi.market, [netuid])
    if not market:
        return None
    return int(market["base_rate_bps" if side == "short" else "long_base_rate_bps"])


def _percent(bps: int) -> str:
    return f"{bps / 100:,.2f}%"


def _rate_fact(base_bps: Optional[int], paid_from: str) -> list[tuple[str, str]]:
    if base_bps is None:
        return []
    return [("interest", f"from {_percent(base_bps)} a year, {paid_from}")]


def _decimal(balance: Balance) -> str:
    return format(balance.decimal, "f")


def show_facts(preview: IntentPreflight, title: str, facts: list[tuple[str, str]]) -> None:
    """Put ``facts`` into a preview: as the review card's stage, and as effect lines
    for the renderings that show no card (a dry run, quiet and JSON sessions)."""
    preview.facts = [*facts, *preview.facts]
    preview.facts_title = title
    preview.effects = [*preview.effects, *(f"{label}: {value}" for label, value in facts)]


@register
@dataclass
class OpenShort(Intent):
    """Open a short on a subnet's alpha: borrow alpha, sell it, and lock TAO as collateral.

    The chain mints ``amount_alpha`` and sells it into the subnet pool. The TAO
    that the sale pays (the proceeds) is locked with ``collateral_tao`` in the
    position. The short owes the alpha back: ``close_short`` buys it back with
    the locked TAO and refunds the rest. The short gains when the alpha price
    falls and loses when it rises.

    The collateral and the proceeds together must reach the cover, a multiple
    of the short's size at the price before the sale (4 times at launch). The
    ``quote_open_short`` read gives the least collateral now. The cover moves
    with the price, so lock more than the minimum. The collateral is fixed at
    the open: there is no top-up.

    Interest accrues in every block and is charged on a fixed interval. It is
    taken from the collateral: the chain buys alpha from the pool with it and
    burns that alpha. This does not lower the alpha the short owes. A short
    whose collateral cannot pay a charge defaults: the chain buys the alpha
    back with the proceeds, as far as they reach, and the position ends. A
    default refunds nothing: TAO the buy-back does not spend goes into the
    pool. Close a short that is in profit before its collateral runs out. A
    short that is still open after the longest duration (7 days at launch) expires:
    the chain closes it in full with no price bound. If the locked TAO cannot
    pay for the whole buy-back, the short stays open and pays the highest rate,
    and the chain tries the close again at each interest charge until the close
    goes through or the short defaults. Close it yourself before the expiry.

    A coldkey holds at most one short on a subnet. The open fails rather than
    selling for less than the quote less ``rate_tolerance``. A plan's
    ``preview`` holds ``proceeds_tao``, ``min_tao_out``, ``cover_tao`` and
    ``min_collateral_tao`` as exact decimal strings.
    """

    op = "open_short"
    signer = "coldkey"
    wraps = (("Lending", "open_short"),)
    mev_shield_default = True
    cli_example = "btcli lending open-short"

    netuid: int = field(metadata={"help": SHORT_NETUID_HELP})
    amount_alpha: Money = field(
        metadata={
            "help": "How much to short, in alpha: the chain mints it and sells it into the pool.",
            "cli_aliases": ("--alpha-amount",),
        }
    )
    collateral_tao: Money = field(
        metadata={
            "help": (
                "Collateral to lock, in TAO, from the free balance. With the proceeds of "
                "the sale it must reach the cover. Interest is taken from it."
            ),
            "cli_aliases": ("--tao-collateral",),
        }
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": SHORT_TOLERANCE_HELP}
    )

    def __post_init__(self):
        self.amount_alpha = alpha_amount(self.amount_alpha, self.netuid)
        self.collateral_tao = tao_amount(self.collateral_tao)
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _quote(self, substrate):
        return _quote(
            substrate, LendingRuntimeApi.quote_open_short, [self.netuid, self.amount_alpha.rao]
        )

    def _min_tao_out(self, proceeds: int) -> int:
        return int(proceeds * (1 - self.rate_tolerance))

    async def _derived_min_tao_out(self, substrate) -> int:
        return self._min_tao_out(int((await self._quote(substrate))["proceeds"]))

    async def build(self, substrate, wallet: Any):
        return await compose_pinned_call(
            substrate,
            "Lending",
            "open_short",
            dict(
                netuid=self.netuid,
                q=self.amount_alpha.rao,
                collateral=self.collateral_tao.rao,
            ),
            derived={"min_tao_out": partial(self._derived_min_tao_out, substrate)},
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote, base_bps, free = await asyncio.gather(
            self._quote(substrate),
            _base_rate_bps(substrate, self.netuid, "short"),
            _free_rao(substrate, dispatch_origin),
        )
        proceeds = substrate.balance(int(quote["proceeds"]), 0)
        cover = substrate.balance(int(quote["cover"]), 0)
        min_collateral = substrate.balance(int(quote["min_collateral"]), 0)
        min_out = substrate.balance(self._min_tao_out(proceeds.rao), 0)
        if self.collateral_tao.rao < min_collateral.rao:
            preview.blocks.append(
                f"the collateral {self.collateral_tao} is below the {min_collateral} this "
                f"short needs now (cover {cover}); lock more collateral or short less"
            )
        if free < self.collateral_tao.rao:
            preview.blocks.append(
                f"the free balance {substrate.balance(free, 0)} cannot pay the collateral "
                f"{self.collateral_tao}"
            )
        show_facts(
            preview,
            "Quote",
            [
                ("sale pays", f"~{proceeds}"),
                ("least accepted", str(min_out)),
                ("collateral", str(self.collateral_tao)),
                ("least collateral", f"~{min_collateral} (cover {cover})"),
                *_rate_fact(base_bps, "taken from the collateral"),
            ],
        )
        preview.preview = {
            "proceeds_tao": _decimal(proceeds),
            "min_tao_out": _decimal(min_out),
            "cover_tao": _decimal(cover),
            "min_collateral_tao": _decimal(min_collateral),
        }
        return preview

    def summary(self) -> str:
        return (
            f"short {self.amount_alpha} on netuid {self.netuid} with {self.collateral_tao} "
            f"of collateral (fails if the sale pays >{self.rate_tolerance:.2%} less)"
        )

    def spend(self) -> Spend:
        return self.collateral_tao


@register
@dataclass
class CloseShort(Intent):
    """Close your short on a subnet: buy the alpha back and get the rest of the locked TAO.

    Closes the whole short; there is no partial close. The chain settles the
    accrued interest from the collateral, buys the owed alpha back from the pool
    with the locked TAO (the proceeds first, then the collateral), burns it, and
    refunds what is left to the coldkey's free balance. The close is paid from
    the locked TAO only: it never takes TAO from the free balance. Interest
    the collateral cannot pay is forgiven at the close.

    The close fails rather than paying more for the buy-back than the quote plus
    ``rate_tolerance``. It fails with ``CloseInsolvent`` when the locked TAO
    cannot pay the buy-back; such a short stays open until the price falls
    enough for a close, or until its collateral runs out and it defaults. The
    ``quote_close_short`` read gives the cost and the refund now. A plan's
    ``preview`` holds ``interest_tao``, ``buyback_cost_tao``, ``max_tao_in`` and
    ``refund_tao`` as exact decimal strings.
    """

    op = "close_short"
    signer = "coldkey"
    wraps = (("Lending", "close_short"),)
    mev_shield_default = True
    cli_example = "btcli lending close-short"

    netuid: int = field(metadata={"help": "Subnet of the short to close."})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": CLOSE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _quote(self, substrate, coldkey_ss58: str):
        return _quote(substrate, LendingRuntimeApi.quote_close_short, [coldkey_ss58, self.netuid])

    def _max_tao_in(self, cost: int) -> int:
        return math.ceil(cost * (1 + self.rate_tolerance))

    async def _derived_max_tao_in(self, substrate, coldkey_ss58: str) -> int:
        return self._max_tao_in(int((await self._quote(substrate, coldkey_ss58))["cost"]))

    async def build(self, substrate, wallet: Any):
        coldkey = self.coldkey_address(wallet)
        return await compose_pinned_call(
            substrate,
            "Lending",
            "close_short",
            dict(netuid=self.netuid),
            derived={"max_tao_in": partial(self._derived_max_tao_in, substrate, coldkey)},
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote = await self._quote(substrate, dispatch_origin)
        interest = substrate.balance(int(quote["interest"]), 0)
        cost = substrate.balance(int(quote["cost"]), 0)
        max_in = substrate.balance(self._max_tao_in(cost.rao), 0)
        refund = substrate.balance(int(quote["refund"]), 0)
        show_facts(
            preview,
            "Quote",
            [
                ("interest", f"~{interest} (buys alpha, which is burned)"),
                ("buy-back costs", f"~{cost}"),
                ("most accepted", str(max_in)),
                ("you get back", f"~{refund}"),
            ],
        )
        preview.preview = {
            "interest_tao": _decimal(interest),
            "buyback_cost_tao": _decimal(cost),
            "max_tao_in": _decimal(max_in),
            "refund_tao": _decimal(refund),
        }
        return preview

    def summary(self) -> str:
        return (
            f"close the short on netuid {self.netuid} "
            f"(fails if the buy-back costs >{self.rate_tolerance:.2%} more)"
        )


@register
@dataclass
class OpenLong(Intent):
    """Open a long on a subnet: lock alpha from your stake and borrow TAO from the pool.

    Locks ``collateral_alpha`` of your stake on ``hotkey_ss58`` and pays
    ``amount_tao`` from the subnet pool to the coldkey's free balance. The chain
    takes alpha out of the pool with the TAO, in the pool's own ratio, so the
    price does not move. The long owes the TAO back: ``close_long`` repays it and
    returns the collateral to the same stake.

    The collateral and the alpha taken out with the TAO together must reach the
    cover. The ``quote_open_long`` read gives a collateral that meets it now. The
    cover moves with the pool, so lock more than the minimum. The collateral is
    fixed at the open: there is no top-up. While it is locked it is not stake
    and earns no emission.

    Interest accrues in every block and is charged on a fixed interval. The
    chain pays it by selling a part of the collateral, with no swap fee, and
    burns the TAO. Interest is never taken from the free balance. A long
    whose collateral a charge uses up defaults, and a long that is still
    open after the longest duration (7 days at launch) defaults too: the pool
    keeps the collateral that pays what the long owes, you keep the borrowed
    TAO, and the rest of the collateral goes back to your stake. Close it
    yourself before that if you want the collateral back.

    A coldkey holds at most one long on a subnet. A plan's ``preview`` holds
    ``lifted_alpha`` and ``min_collateral_alpha`` (None when no collateral
    covers the amount) as exact decimal strings.
    """

    op = "open_long"
    signer = "coldkey"
    wraps = (("Lending", "open_long"),)
    cli_example = "btcli lending open-long"

    netuid: int = field(metadata={"help": LONG_NETUID_HELP})
    amount_tao: Money = field(
        metadata={
            "help": "How much to borrow, in TAO: the pool pays it to the coldkey's free balance.",
            "cli_aliases": ("--tao-amount",),
        }
    )
    collateral_alpha: Money = field(
        metadata={
            "help": (
                "Collateral to lock, in alpha, from your stake on the hotkey. Interest is "
                "paid by sales of it."
            ),
            "cli_aliases": ("--alpha-collateral",),
        }
    )
    hotkey_ss58: str = field(
        metadata={"help": "Hotkey whose stake the collateral is taken from and returned to."}
    )

    def __post_init__(self):
        self.amount_tao = tao_amount(self.amount_tao)
        self.collateral_alpha = alpha_amount(self.collateral_alpha, self.netuid)

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.Lending.open_long(
                netuid=self.netuid,
                lifted_tao=self.amount_tao.rao,
                collateral_alpha=self.collateral_alpha.rao,
                hotkey=self.hotkey_ss58,
            )
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote, base_bps, stake = await asyncio.gather(
            _quote(
                substrate,
                LendingRuntimeApi.quote_open_long,
                [self.netuid, self.amount_tao.rao, self.collateral_alpha.rao],
            ),
            _base_rate_bps(substrate, self.netuid, "long"),
            _staked_rao(substrate, self.hotkey_ss58, dispatch_origin, self.netuid),
        )
        lifted = int(quote["lifted_alpha"])
        required = int(quote["required_alpha"])
        coverable = required < U64_MAX
        least = substrate.balance(max(required - lifted, 0), self.netuid) if coverable else None
        if not coverable:
            preview.blocks.append(
                f"no collateral covers a loan of {self.amount_tao} on netuid {self.netuid} "
                "now; borrow less"
            )
        elif self.collateral_alpha.rao + lifted < required:
            preview.blocks.append(
                f"the collateral {self.collateral_alpha} is below the {least} this long "
                "needs now; lock more collateral or borrow less"
            )
        if stake < self.collateral_alpha.rao:
            preview.blocks.append(
                f"the stake on {self.hotkey_ss58} on netuid {self.netuid} is "
                f"{substrate.balance(stake, self.netuid)}; it cannot give "
                f"{self.collateral_alpha} of collateral"
            )
        if least is None:
            least_text = "none covers this amount"
        elif required == 0:
            least_text = "none (the cover check is off)"
        else:
            least_text = f"~{least}"
        show_facts(
            preview,
            "Quote",
            [
                ("you receive", str(self.amount_tao)),
                ("collateral", f"{self.collateral_alpha} from the stake on {self.hotkey_ss58}"),
                ("least collateral", least_text),
                ("leaves the pool", f"~{substrate.balance(lifted, self.netuid)} with the TAO"),
                *_rate_fact(base_bps, "paid by sales of the collateral"),
            ],
        )
        preview.preview = {
            "lifted_alpha": _decimal(substrate.balance(lifted, self.netuid)),
            "min_collateral_alpha": None if least is None else _decimal(least),
        }
        return preview

    def summary(self) -> str:
        return (
            f"borrow {self.amount_tao} on netuid {self.netuid} against "
            f"{self.collateral_alpha} of stake on {self.hotkey_ss58}"
        )


@register
@dataclass
class CloseLong(Intent):
    """Close your long on a subnet: repay the borrowed TAO and get the collateral back.

    Closes the whole long; there is no partial close. The chain settles the
    accrued interest by selling a part of the collateral, takes the borrowed TAO
    from the coldkey's free balance, puts it and the alpha it was taken out with
    back into the pool, and returns what is left of the collateral to your stake
    on the hotkey it came from.

    Have the borrowed TAO as free balance: the close fails with
    ``InsufficientBalance`` without it. The free balance pays the borrowed TAO
    only, never interest: the interest is paid by the sale of collateral,
    whatever that sale pays.
    The ``quote_close_long`` read gives the amounts now. A plan's ``preview``
    holds ``interest_tao``, ``interest_alpha_sold``, ``repay_tao`` and
    ``collateral_returned_alpha`` as exact decimal strings.
    """

    op = "close_long"
    signer = "coldkey"
    wraps = (("Lending", "close_long"),)
    cli_example = "btcli lending close-long"

    netuid: int = field(metadata={"help": "Subnet of the long to close."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.Lending.close_long(netuid=self.netuid))

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote, free = await asyncio.gather(
            _quote(substrate, LendingRuntimeApi.quote_close_long, [dispatch_origin, self.netuid]),
            _free_rao(substrate, dispatch_origin),
        )
        interest = substrate.balance(int(quote["interest_burned"]), 0)
        sold = substrate.balance(int(quote["alpha_sold"]), self.netuid)
        repay = substrate.balance(int(quote["lifted_tao"]), 0)
        returned = substrate.balance(int(quote["collateral_returned"]), self.netuid)
        if free < repay.rao:
            preview.blocks.append(
                f"the close repays {repay} from the free balance, which is "
                f"{substrate.balance(free, 0)}"
            )
        show_facts(
            preview,
            "Quote",
            [
                ("you repay", str(repay)),
                ("interest", f"~{interest}, paid by a sale of ~{sold} of collateral"),
                ("back to stake", f"~{returned}"),
            ],
        )
        preview.preview = {
            "interest_tao": _decimal(interest),
            "interest_alpha_sold": _decimal(sold),
            "repay_tao": _decimal(repay),
            "collateral_returned_alpha": _decimal(returned),
        }
        return preview

    def summary(self) -> str:
        return f"close the long on netuid {self.netuid} and repay the borrowed TAO"

    def spend(self) -> Spend:
        # The close repays the borrowed TAO, an amount the position holds on chain.
        return UNBOUNDED
