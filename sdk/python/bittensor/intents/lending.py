"""Lending intents: open and close shorts, borrows and buying longs.

The chain names a borrow `long` (`open_long`, `close_long`) and a buying long
`buy_long` (`open_buy_long`, `close_buy_long`). `btcli lending borrow` is the
first and `btcli lending long` is the second.

The root switches and parameters are in ``lending_admin``.
"""

from __future__ import annotations

import asyncio
import math
from dataclasses import dataclass, field
from datetime import timedelta
from fractions import Fraction
from functools import partial
from typing import Any, ClassVar, Optional

from .._generated import calls
from .._generated.runtime_apis import LendingRuntimeApi, StakeInfoRuntimeApi
from .._pinned import compose_pinned_call
from .._transport.errors import RuntimeApiNotFound
from ..balance import Balance
from ..hyperparams import U64_MAX
from ..reads.lending import NO_LENDING, quote_or_raise
from ..result import BittensorError, ChainError
from ..timelock import format_duration
from ._money import UNBOUNDED, Money, Spend, alpha_amount, tao_amount
from .base import Intent, IntentPreflight
from .registry import register
from .staking import DEFAULT_RATE_TOLERANCE, _check_rate_tolerance

SHORT_NETUID_HELP = "Subnet whose alpha the short borrows and sells."
LONG_NETUID_HELP = "Subnet whose pool the long borrows TAO from."
BUY_TOLERANCE_HELP = (
    "How far the pool may move between the quote and the open, as a fraction "
    "(0.05 = 5%). The open fails with `SlippageExceeded` instead of buying more "
    "than this below the quote. It is also the cushion on the collateral: with "
    "--tao the command locks this much more alpha than the cover needs now, and "
    "with --alpha it borrows the most TAO that the alpha covers with this much to "
    "spare."
)
SHORT_TOLERANCE_HELP = (
    "How far the pool may move between the quote and the open, as a fraction "
    "(0.05 = 5%). The open fails with `SlippageExceeded` instead of selling for "
    "more than this below the quote. The command also locks a cushion of "
    "collateral for it: enough to meet the cover at the worst price this allows."
)
SHORT_COLLATERAL_HELP = (
    "TAO collateral to lock. Omit it and the command locks what the cover needs "
    "now plus the cushion of --rate-tolerance. With it, the command locks exactly "
    "this amount and adds no cushion."
)
LONG_TOLERANCE_HELP = (
    "Cushion on the collateral, as a fraction (0.05 = 5%). With --tao the command "
    "locks this much more alpha than the cover needs now. With --alpha it borrows "
    "the most TAO that the alpha covers with this much to spare. A move of the pool "
    "that raises the cover by no more than this does not fail the open."
)
LONG_COLLATERAL_HELP = (
    "Alpha to lock for the TAO named by --tao, from the stake on the hotkey. Omit "
    "it and the command locks the least alpha the cover needs now plus the cushion "
    "of --rate-tolerance. With it, the command locks exactly this amount and adds "
    "no cushion. Not with --alpha, which already names the alpha to lock."
)
CLOSE_TOLERANCE_HELP = (
    "Maximum buy-back TAO is the quoted cost × (1 + this fraction). The default is "
    "0.05: quoted cost × 1.05 (5% above the quote). Set --rate-tolerance to override "
    "the default. The close fails with `SlippageExceeded` instead of paying more."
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


def _approx_time(blocks: int, seconds_per_block: float) -> str:
    """About how long a number of blocks takes, in its two largest units."""
    parts = format_duration(timedelta(seconds=blocks * seconds_per_block)).split()
    return "about " + " ".join(parts[:2])


async def _term_facts(substrate, side: str) -> list[tuple[str, str]]:
    """How long a new position may stay open and how its interest is charged, as
    review facts. ``side`` is ``short`` or ``long`` (borrows and longs share the
    long parameters). Empty when the parameters cannot be read: these facts
    inform the review and never stop it."""
    try:
        params, long_params, seconds = await asyncio.gather(
            lending_runtime_call(substrate, LendingRuntimeApi.params, []),
            lending_runtime_call(substrate, LendingRuntimeApi.long_params, []),
            substrate.block_time(),
        )
        if side == "short":
            longest = int(params["short"]["max_short_duration_blocks"])
            ending = "the chain closes it at a random block within the next day"
        else:
            longest = int(long_params["long"]["max_long_duration_blocks"])
            ending = "the chain ends it at a random block within the next day"
        lending = params["lending"]
        interval = int(lending["charge_interval_blocks"])
        cap = int(lending["rate_cap_bps"])
    except Exception:
        return []
    return [
        (
            "longest duration",
            f"{longest:,} blocks ({_approx_time(longest, seconds)}); after that {ending}",
        ),
        (
            "interest charged",
            f"every {interval:,} blocks ({_approx_time(interval, seconds)}); "
            f"the rate can rise to at most {_percent(cap)} a year",
        ),
    ]


def _decimal(balance: Balance) -> str:
    return format(balance.decimal, "f")


# A quote that fails for one of these is "this size does not fit", not "lending
# is off". The search treats them as a size that is not openable.
_LONG_SIZE_ERRORS = frozenset({"BelowMinNotional", "LongInterestCapExceeded", "InvalidAmount"})


async def _long_quote(
    substrate,
    netuid: int,
    lifted_tao: int,
    collateral: int,
    method: tuple = LendingRuntimeApi.quote_open_long,
) -> Any:
    """The open quote of a borrow or of a buying long (`method`), or a size error.

    Any other chain error is raised.
    """
    try:
        return await _quote(substrate, method, [netuid, lifted_tao, collateral])
    except ChainError as error:
        if error.name not in _LONG_SIZE_ERRORS:
            raise
        return error


def _long_covered(quote: Any, collateral: int) -> bool:
    """Whether `collateral` meets the cover the quote reports, to the rao."""
    if isinstance(quote, ChainError):
        return False
    required = int(quote["required_alpha"])
    if required >= U64_MAX:
        return False
    return collateral + int(quote["lifted_alpha"]) >= required


async def most_borrowable_tao(
    substrate,
    netuid: int,
    collateral: int,
    method: tuple = LendingRuntimeApi.quote_open_long,
) -> int:
    """The most TAO `collateral` can borrow, in rao.

    The ceiling is the chain's own room under the lift cap (`long_cap_room`:
    the borrowed TAO of the subnet's longs may be at most the configured share
    of the pool TAO after the lift). Below that, the most TAO is the largest
    amount whose open quote (`method`) says this collateral meets the cover.
    """
    market = await lending_runtime_call(substrate, LendingRuntimeApi.market, [netuid])
    if not market:
        raise BittensorError(f"netuid {netuid} does not exist")
    room = int(market["long_cap_room"])
    if room <= 0 or collateral <= 0:
        return 0
    low, high = 1, room
    best = 0
    while low <= high:
        mid = (low + high) // 2
        quote = await _long_quote(substrate, netuid, mid, collateral, method)
        if _long_covered(quote, collateral):
            best = mid
            low = mid + 1
        else:
            high = mid - 1
    return best


async def least_long_collateral(
    substrate,
    netuid: int,
    lifted_tao: int,
    method: tuple = LendingRuntimeApi.quote_open_long,
) -> Optional[int]:
    """The least alpha, in rao, that covers a loan of `lifted_tao`.

    `None` when the quote says no collateral covers the loan. A loan the chain
    rejects for its size (too small, past the cap, larger than the pool) raises
    that error. The answer is the smallest collateral whose open quote
    (`method`) reports the cover met, so it matches the check the open will run.
    """
    quote = await _quote(substrate, method, [netuid, lifted_tao, 0])
    if int(quote["required_alpha"]) == 0:
        return 0
    if not _long_covered(quote, 0) and int(quote["required_alpha"]) >= U64_MAX:
        return None
    high = max(int(quote["required_alpha"]), 1)
    covered_high = False
    for _ in range(16):
        probe = await _long_quote(substrate, netuid, lifted_tao, high, method)
        if _long_covered(probe, high):
            covered_high = True
            break
        if isinstance(probe, ChainError):
            raise probe
        required = int(probe["required_alpha"])
        if required >= U64_MAX:
            return None
        high = max(high + 1, required)
    if not covered_high:
        return None
    low, best = 0, high
    while low <= high:
        mid = (low + high) // 2
        probe = await _long_quote(substrate, netuid, lifted_tao, mid, method)
        if _long_covered(probe, mid):
            best = mid
            high = mid - 1
        else:
            low = mid + 1
    return best


def _one_plus(tolerance: float) -> Fraction:
    """`1 + tolerance` as an exact fraction of the decimal the user typed."""
    return 1 + Fraction(str(tolerance))


def cushioned_short_collateral(cover: int, min_tao_out: int, tolerance: float) -> int:
    """The TAO collateral, in rao, that still meets the cover of a short at the
    worst price `tolerance` allows: `ceil(cover * (1 + tolerance)) - min_tao_out`.

    `cover` is the cover the quote reports. The chain asks for
    `collateral + proceeds >= cover`, with the cover on the price at the start of
    the block of the open. If that price is up to `tolerance` above the quote,
    the cover is at most `cover * (1 + tolerance)`. The sale pays at least
    `min_tao_out`, or the open fails for its price bound. So this collateral
    meets the cover for every move the price bound lets through.
    """
    return max(math.ceil(cover * _one_plus(tolerance)) - min_tao_out, 0)


def cushioned_long_collateral(least: int, tolerance: float) -> int:
    """`ceil(least * (1 + tolerance))`: the alpha to lock, in rao, for a loan whose
    cover needs `least` now."""
    return math.ceil(least * _one_plus(tolerance))


def collateral_less_cushion(collateral: int, tolerance: float) -> int:
    """`floor(collateral / (1 + tolerance))`: the alpha, in rao, a loan may need now
    so that `collateral` still covers it with the cushion to spare."""
    return math.floor(collateral / _one_plus(tolerance))


def show_facts(preview: IntentPreflight, title: str, facts: list[tuple[str, str]]) -> None:
    """Put ``facts`` into a preview: as the review card's stage, and as effect lines
    for the renderings that show no card (a dry run, quiet and JSON sessions)."""
    preview.facts = [*facts, *preview.facts]
    preview.facts_title = title
    preview.effects = [*preview.effects, *(f"{label}: {value}" for label, value in facts)]


@register
@dataclass
class OpenShort(Intent):
    """Open a short on a subnet's alpha: name the alpha to sell.

    The chain mints ``alpha`` and sells it into the subnet pool. The TAO the
    sale pays (the proceeds) is locked with your TAO collateral. The short owes
    the alpha back: ``close_short`` buys it back with the locked TAO and refunds
    the rest. The short gains when the alpha price falls and loses when it
    rises.

    The collateral and the proceeds together must reach the cover, a multiple
    of the short's size at the price at the start of the block of the open (4
    times at launch). The collateral is fixed at the open: there is no top-up.

    The command reads ``quote_open_short`` and fills in the collateral. The
    pool can move between the quote and the open, so it does not lock the bare
    minimum of the quote. It locks ``ceil(cover * (1 + rate_tolerance)) -
    min_tao_out``: enough to meet the cover when the price is up to
    ``rate_tolerance`` above the quote and the sale pays as little as the price
    bound allows. A move inside the tolerance does not fail the open. A larger
    move does: with ``SlippageExceeded`` when the sale pays too little, and
    with ``CoverageNotMet`` when the price rose too far. Pass ``collateral`` to
    lock your own amount; the command then adds no cushion.

    Interest accrues in every block and is charged on a fixed interval. It is
    taken from the collateral and burned as TAO: it leaves the total supply of
    TAO, and the pool is not touched. This does not lower the alpha the short
    owes. A short
    whose collateral cannot pay a charge defaults: the chain buys the alpha
    back with the proceeds, as far as they reach, and the position ends. A
    default refunds nothing: TAO the buy-back does not spend goes into the
    pool. Close a short that is in profit before its collateral runs out. A
    short that is still open after the longest duration (7 days at launch) is
    closed by the chain, in full and with no price bound, at a random block of
    the next day: no one knows the block ahead of time. If the locked TAO cannot
    pay for the whole buy-back, the short stays open and pays the highest rate,
    and the chain tries the close again at each interest charge until the close
    goes through or the short defaults. Close it yourself before the 7 days end
    if you want your own price limit.

    A coldkey holds at most one short on a subnet. The open fails rather than
    selling for less than the quote less ``rate_tolerance``. A plan's
    ``preview`` holds ``proceeds_tao``, ``min_tao_out``, ``cover_tao``,
    ``min_collateral_tao`` (the least collateral on the pool as it is now) and
    ``collateral_tao`` (what the open locks) as exact decimal strings.
    """

    op = "open_short"
    signer = "coldkey"
    wraps = (("Lending", "open_short"),)
    mev_shield_default = True
    cli_example = "btcli lending short open"

    netuid: int = field(metadata={"help": SHORT_NETUID_HELP})
    alpha: Money = field(
        metadata={
            "help": (
                "Alpha to sell. The chain mints it and sells it into the pool. "
                "The command locks the TAO collateral the cover needs, with a "
                "cushion for a move of the pool within --rate-tolerance."
            ),
        }
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": SHORT_TOLERANCE_HELP}
    )
    collateral: Optional[Money] = field(default=None, metadata={"help": SHORT_COLLATERAL_HELP})

    def __post_init__(self):
        self.alpha = alpha_amount(self.alpha, self.netuid)
        if self.collateral is not None:
            self.collateral = tao_amount(self.collateral)
        self._collateral_rao: Optional[int] = None
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _quote(self, substrate):
        return _quote(substrate, LendingRuntimeApi.quote_open_short, [self.netuid, self.alpha.rao])

    async def _collateral(self, substrate) -> int:
        """The TAO collateral the open locks, in rao: the caller's own amount, or
        what the quote's cover needs at the worst price the tolerance allows."""
        if self._collateral_rao is None:
            if self.collateral is not None:
                self._collateral_rao = self.collateral.rao
            else:
                quote = await self._quote(substrate)
                self._collateral_rao = cushioned_short_collateral(
                    int(quote["cover"]),
                    self._min_tao_out(int(quote["proceeds"])),
                    self.rate_tolerance,
                )
        return self._collateral_rao

    def _min_tao_out(self, proceeds: int) -> int:
        return int(proceeds * (1 - self.rate_tolerance))

    async def _derived_min_tao_out(self, substrate) -> int:
        return self._min_tao_out(int((await self._quote(substrate))["proceeds"]))

    async def build(self, substrate, wallet: Any):
        collateral = await self._collateral(substrate)
        return await compose_pinned_call(
            substrate,
            "Lending",
            "open_short",
            dict(netuid=self.netuid, q=self.alpha.rao, collateral=collateral),
            derived={"min_tao_out": partial(self._derived_min_tao_out, substrate)},
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote, base_bps, free, terms = await asyncio.gather(
            self._quote(substrate),
            _base_rate_bps(substrate, self.netuid, "short"),
            _free_rao(substrate, dispatch_origin),
            _term_facts(substrate, "short"),
        )
        proceeds = substrate.balance(int(quote["proceeds"]), 0)
        cover = substrate.balance(int(quote["cover"]), 0)
        least = substrate.balance(int(quote["min_collateral"]), 0)
        collateral = substrate.balance(await self._collateral(substrate), 0)
        min_out = substrate.balance(self._min_tao_out(proceeds.rao), 0)
        if collateral.rao < least.rao:
            preview.blocks.append(
                f"the collateral {collateral} is below the {least} the cover needs now"
            )
        if free < collateral.rao:
            preview.blocks.append(
                f"the free balance {substrate.balance(free, 0)} cannot pay the "
                f"{collateral} of collateral this short locks"
            )
        if self.collateral is None:
            locked = f"{collateral} of collateral, with the cushion"
            cushion = f"a move of the pool of up to {self.rate_tolerance:.2%}"
        else:
            locked = f"{collateral} of collateral, the amount you set"
            cushion = "none: you set the collateral"
        show_facts(
            preview,
            "Quote",
            [
                (
                    "what happens",
                    f"the chain mints {self.alpha} and sells it into the pool for about "
                    f"{proceeds}; your {collateral} of free TAO and the sale's TAO are "
                    "locked until the short closes. You owe the alpha back: the short "
                    "gains if the alpha price falls and loses if it rises",
                ),
                ("you sell", str(self.alpha)),
                ("you lock", locked),
                ("least collateral", f"{least} on the pool now (cover {cover})"),
                ("the cushion covers", cushion),
                ("sale pays", f"~{proceeds}"),
                ("least accepted", str(min_out)),
                *_rate_fact(base_bps, "taken from the collateral"),
                *terms,
            ],
        )
        preview.preview = {
            "proceeds_tao": _decimal(proceeds),
            "min_tao_out": _decimal(min_out),
            "cover_tao": _decimal(cover),
            "min_collateral_tao": _decimal(least),
            "collateral_tao": _decimal(collateral),
        }
        return preview

    def summary(self) -> str:
        collateral = (
            ""
            if self._collateral_rao is None
            else f" with {Balance.from_rao(self._collateral_rao)} of collateral"
        )
        return (
            f"short {self.alpha} on netuid {self.netuid}{collateral} "
            f"(fails if the sale pays >{self.rate_tolerance:.2%} less)"
        )

    def spend(self) -> Spend:
        if self._collateral_rao is None:
            return UNBOUNDED
        return Balance.from_rao(self._collateral_rao)


@register
@dataclass
class OpenShortWithRootStake(Intent):
    """Open a short whose collateral is a lock on your root stake.

    Same economics as :class:`OpenShort`, except the collateral ``C`` is not taken from
    free TAO: it locks ``C`` of your existing stake on root (netuid 0) on ``hotkey_ss58``.
    That stake stays staked and keeps earning root dividends; only the locked amount cannot
    be unstaked, moved, transferred, or swapped. Sale proceeds stay in lending custody. The
    free-TAO call ``open_short`` is unchanged.
    """

    op = "open_short_with_root_stake"
    signer = "coldkey"
    wraps = (("Lending", "open_short_with_root_stake"),)
    mev_shield_default = True
    cli_example = "btcli lending short open-with-root-stake"

    netuid: int = field(metadata={"help": SHORT_NETUID_HELP})
    alpha: Money = field(
        metadata={
            "help": (
                "Alpha to sell. The chain mints or lifts it and sells it into the pool. "
                "Your root stake on --hotkey must cover the collateral."
            ),
        }
    )
    hotkey_ss58: str = field(
        metadata={
            "help": "Hotkey whose root stake is locked as collateral. The stake stays on root.",
        }
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": SHORT_TOLERANCE_HELP}
    )
    collateral: Optional[Money] = field(default=None, metadata={"help": SHORT_COLLATERAL_HELP})

    def __post_init__(self):
        self.alpha = alpha_amount(self.alpha, self.netuid)
        if self.collateral is not None:
            self.collateral = tao_amount(self.collateral)
        self._collateral_rao: Optional[int] = None
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _quote(self, substrate):
        return _quote(substrate, LendingRuntimeApi.quote_open_short, [self.netuid, self.alpha.rao])

    async def _collateral(self, substrate) -> int:
        if self._collateral_rao is None:
            if self.collateral is not None:
                self._collateral_rao = self.collateral.rao
            else:
                quote = await self._quote(substrate)
                self._collateral_rao = cushioned_short_collateral(
                    int(quote["cover"]),
                    self._min_tao_out(int(quote["proceeds"])),
                    self.rate_tolerance,
                )
        return self._collateral_rao

    def _min_tao_out(self, proceeds: int) -> int:
        return int(proceeds * (1 - self.rate_tolerance))

    async def _derived_min_tao_out(self, substrate) -> int:
        return self._min_tao_out(int((await self._quote(substrate))["proceeds"]))

    async def build(self, substrate, wallet: Any):
        collateral = await self._collateral(substrate)
        return await compose_pinned_call(
            substrate,
            "Lending",
            "open_short_with_root_stake",
            dict(
                netuid=self.netuid,
                q=self.alpha.rao,
                collateral=collateral,
                hotkey=self.hotkey_ss58,
            ),
            derived={"min_tao_out": partial(self._derived_min_tao_out, substrate)},
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote, free_root = await asyncio.gather(
            self._quote(substrate),
            _staked_rao(substrate, self.hotkey_ss58, dispatch_origin, 0),
        )
        collateral = await self._collateral(substrate)
        if free_root < collateral:
            raise BittensorError(
                "Not enough free root stake on this hotkey for the short collateral "
                f"(need {Balance.from_rao(collateral)}, have {Balance.from_rao(free_root)})."
            )
        preview.preview = {
            **(preview.preview or {}),
            "proceeds_tao": _decimal(Balance.from_rao(int(quote["proceeds"]))),
            "cover_tao": _decimal(Balance.from_rao(int(quote["cover"]))),
            "collateral_tao": _decimal(Balance.from_rao(collateral)),
            "hotkey": self.hotkey_ss58,
        }
        return preview

    def summary(self) -> str:
        collateral = (
            ""
            if self._collateral_rao is None
            else f" with {Balance.from_rao(self._collateral_rao)} locked on root"
        )
        hk = self.hotkey_ss58
        short_hk = f"{hk[:8]}…" if len(hk) > 8 else hk
        return f"short {self.alpha} on netuid {self.netuid}{collateral} (root hotkey {short_hk})"

    def spend(self) -> Spend:
        return UNBOUNDED

    def touches_netuids(self) -> list[int]:
        # Root stake (netuid 0) is locked as collateral alongside the short's netuid.
        netuids = [0]
        if self.netuid != 0:
            netuids.append(self.netuid)
        return netuids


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
    ``quote_close_short`` read gives the cost and the refund now. That cost is
    what the close pays: the pool formula rounded up, plus the safety margin.
    The quote and the close are the same numbers. A plan's
    ``preview`` holds ``interest_tao``, ``buyback_cost_tao``, ``max_tao_in`` and
    ``refund_tao`` as exact decimal strings.
    """

    op = "close_short"
    signer = "coldkey"
    wraps = (("Lending", "close_short"),)
    mev_shield_default = True
    cli_example = "btcli lending short close"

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
                (
                    "what happens",
                    f"the locked TAO buys back the alpha the short owes, about {cost}, and "
                    f"pays the interest; the rest, about {refund}, returns to your free "
                    "balance",
                ),
                ("interest", f"~{interest} (burned)"),
                ("buy-back costs", f"~{cost}"),
                (
                    "most accepted",
                    f"{max_in} ({self.rate_tolerance:.2%} above the quote; "
                    + (
                        "set with --rate-tolerance"
                        if getattr(self, "_rate_tolerance_set", False)
                        else "the default; change with --rate-tolerance"
                    )
                    + ")",
                ),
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
    """Open a long on a subnet. Pass the alpha to lock, or the TAO to borrow.

    ``--alpha`` locks that alpha from the stake on ``hotkey`` and borrows the
    most TAO the cover allows, and no more than the lift cap (the borrowed TAO
    of the subnet's longs may be at most the configured share of the pool TAO
    after the lift). ``--tao`` borrows that TAO and locks the alpha
    ``quote_open_long`` says the cover needs. Pass one of the two, not both.
    The chain takes alpha out of the pool with the TAO, in the pool's own
    ratio, so the price does not move. The long owes the TAO back:
    ``close_long`` repays it and returns the collateral to the same stake.

    The pool can move between the quote and the open, and the cover moves with
    it. So the command keeps a cushion of ``rate_tolerance`` on the collateral.
    With ``--tao`` it locks ``ceil(least * (1 + rate_tolerance))``, where
    ``least`` is the least alpha the cover needs now. With ``--alpha`` it
    borrows the most TAO that ``alpha / (1 + rate_tolerance)`` covers, and
    locks all of the alpha. A move that raises the cover by no more than the
    tolerance does not fail the open; a larger move fails it with
    ``CoverageNotMet``. Pass ``--collateral`` with ``--tao`` to lock your own
    amount; the command then adds no cushion.

    The collateral is fixed at the open: there is no top-up. While it is locked
    it is not stake and earns no emission.

    Interest accrues in every block and is charged on a fixed interval. The
    chain pays it by selling a part of the collateral, with no swap fee, and
    burns the TAO. Interest is never taken from the free balance. A long
    whose collateral a charge uses up defaults, and a long that is still
    open after the longest duration (7 days at launch) defaults too: the pool
    keeps the collateral that pays what the long owes, you keep the borrowed
    TAO, and the rest of the collateral goes back to your stake. Close it
    yourself before that if you want the collateral back.

    A coldkey holds at most one long on a subnet. A plan's ``preview`` holds
    ``borrowed_tao`` and ``collateral_alpha`` as exact decimal strings.
    """

    op = "open_long"
    signer = "coldkey"
    wraps = (("Lending", "open_long"),)
    cli_example = "btcli lending borrow open"
    # The `LendingRuntimeApi` method that quotes this open.
    quote_method_name: ClassVar[str] = "quote_open_long"

    @property
    def quote_method(self) -> tuple:
        return getattr(LendingRuntimeApi, self.quote_method_name)

    netuid: int = field(metadata={"help": LONG_NETUID_HELP})
    hotkey_ss58: str = field(
        metadata={"help": "Hotkey whose stake the collateral is taken from and returned to."}
    )
    tao: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "TAO to borrow. The pool pays it to the free balance. The command "
                "locks the least alpha the cover needs now, plus the cushion of "
                "--rate-tolerance. Pass this or --alpha, not both."
            ),
        },
    )
    alpha: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "Alpha to lock, from the stake on the hotkey. The command borrows "
                "the most TAO this alpha covers with the cushion of --rate-tolerance "
                "to spare, within the lift cap. Pass this or --tao, not both."
            ),
        },
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": LONG_TOLERANCE_HELP}
    )
    collateral: Optional[Money] = field(default=None, metadata={"help": LONG_COLLATERAL_HELP})

    def __post_init__(self):
        if (self.tao is None) == (self.alpha is None):
            raise ValueError("pass --tao or --alpha, not both")
        if self.collateral is not None and self.alpha is not None:
            raise ValueError(
                "pass --alpha or --collateral, not both: --alpha already names the alpha to lock"
            )
        if self.tao is not None:
            self.tao = tao_amount(self.tao)
        if self.alpha is not None:
            self.alpha = alpha_amount(self.alpha, self.netuid)
        if self.collateral is not None:
            self.collateral = alpha_amount(self.collateral, self.netuid)
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)
        self._lifted_tao: Optional[int] = None
        self._collateral_rao: Optional[int] = None
        # The least alpha the cover needs now, when the command sized the collateral.
        self._least_rao: Optional[int] = None

    async def _resolve(self, substrate) -> None:
        """Fill the borrowed TAO and the locked alpha from the chain's quote."""
        if self._lifted_tao is not None:
            return
        if self.tao is not None:
            lifted = self.tao.rao
            least = await least_long_collateral(substrate, self.netuid, lifted, self.quote_method)
            if least is None:
                raise BittensorError(
                    f"no collateral covers a loan of {self.tao} on netuid {self.netuid}"
                )
            self._least_rao = least
            # The caller's own amount, or the least with the cushion on top.
            collateral = (
                self.collateral.rao
                if self.collateral is not None
                else cushioned_long_collateral(least, self.rate_tolerance)
            )
        else:
            collateral = self.alpha.rao
            # The loan that the alpha covers with the cushion to spare.
            lifted = await most_borrowable_tao(
                substrate,
                self.netuid,
                collateral_less_cushion(collateral, self.rate_tolerance),
                self.quote_method,
            )
            if lifted <= 0:
                raise BittensorError(
                    f"{self.alpha} on netuid {self.netuid} cannot borrow: the cover or "
                    "the lift cap leaves no loan"
                )
        self._lifted_tao = lifted
        self._collateral_rao = collateral

    def _size_facts(self, substrate, verb: str, most: str) -> list[tuple[str, str]]:
        """The size of the open as the review shows it: the TAO, the alpha locked,
        and the cushion. `verb` and `most` name the TAO for this kind of long."""
        borrowed = substrate.balance(self._lifted_tao, 0)
        collateral = substrate.balance(self._collateral_rao, self.netuid)
        cushion = f"a rise of the cover of up to {self.rate_tolerance:.2%}"
        if self.tao is None:
            return [
                ("you lock", str(collateral)),
                (most, str(borrowed)),
                ("the cushion covers", cushion),
            ]
        least = substrate.balance(self._least_rao, self.netuid)
        if self.collateral is not None:
            return [
                (verb, str(borrowed)),
                ("you lock", f"{collateral}, the amount you set"),
                ("least collateral", f"{least} on the pool now"),
                ("the cushion covers", "none: you set the collateral"),
            ]
        return [
            (verb, str(borrowed)),
            ("you lock", f"{collateral}, with the cushion"),
            ("least collateral", f"{least} on the pool now"),
            ("the cushion covers", cushion),
        ]

    def _cover_block(self, substrate, quote: dict) -> Optional[str]:
        """Why the collateral does not meet the cover of the quote, or None."""
        if _long_covered(quote, self._collateral_rao):
            return None
        collateral = substrate.balance(self._collateral_rao, self.netuid)
        return f"the collateral {collateral} does not meet the cover of this loan now"

    async def build(self, substrate, wallet: Any):
        await self._resolve(substrate)
        return await substrate.compose(
            calls.Lending.open_long(
                netuid=self.netuid,
                lifted_tao=self._lifted_tao,
                collateral_alpha=self._collateral_rao,
                hotkey=self.hotkey_ss58,
            )
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        try:
            await self._resolve(substrate)
        except (BittensorError, ChainError) as error:
            preview.blocks.append(str(error))
            if isinstance(error, ChainError):
                preview.chain_error = error
            return preview
        borrowed = substrate.balance(self._lifted_tao, 0)
        collateral = substrate.balance(self._collateral_rao, self.netuid)
        base_bps, stake, terms = await asyncio.gather(
            _base_rate_bps(substrate, self.netuid, "long"),
            _staked_rao(substrate, self.hotkey_ss58, dispatch_origin, self.netuid),
            _term_facts(substrate, "long"),
        )
        quote = await _quote(
            substrate,
            LendingRuntimeApi.quote_open_long,
            [self.netuid, self._lifted_tao, self._collateral_rao],
        )
        lifted = substrate.balance(int(quote["lifted_alpha"]), self.netuid)
        if stake < collateral.rao:
            preview.blocks.append(
                f"the stake on {self.hotkey_ss58} on netuid {self.netuid} is "
                f"{substrate.balance(stake, self.netuid)}; it cannot lock {collateral}"
            )
        covered = self._cover_block(substrate, quote)
        if covered is not None:
            preview.blocks.append(covered)
        show_facts(
            preview,
            "Quote",
            [
                (
                    "what happens",
                    f"{collateral} of your stake on {self.hotkey_ss58} is locked and you "
                    f"receive {borrowed} in your free balance now. To unlock the alpha, "
                    "close the borrow: you repay the TAO and the interest is paid from "
                    "the locked alpha",
                ),
                *self._size_facts(substrate, "you borrow", "most you can borrow"),
                ("from the stake on", self.hotkey_ss58),
                ("leaves the pool", f"~{lifted} with the TAO"),
                *_rate_fact(base_bps, "paid by sales of the collateral"),
                *terms,
            ],
        )
        preview.preview = {
            "borrowed_tao": _decimal(borrowed),
            "collateral_alpha": _decimal(collateral),
            "lifted_alpha": _decimal(lifted),
        }
        return preview

    def summary(self) -> str:
        borrowed = Balance.from_rao(self._lifted_tao) if self._lifted_tao is not None else self.tao
        collateral = (
            Balance.from_rao(self._collateral_rao, self.netuid)
            if self._collateral_rao is not None
            else self.alpha
        )
        against = (
            f"the stake the cover needs on {self.hotkey_ss58}"
            if collateral is None
            else f"{collateral} of stake on {self.hotkey_ss58}"
        )
        return f"borrow {borrowed} on netuid {self.netuid} against {against}"

    def spend(self) -> Spend:
        # Locks alpha stake as collateral that can be sold for interest or forfeited on default.
        return UNBOUNDED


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
    cli_example = "btcli lending borrow close"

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
            short = repay.rao - free
            preview.blocks.append(
                f"you need {substrate.balance(short, 0)} more TAO: the close repays "
                f"{repay} and the free balance is {substrate.balance(free, 0)}"
            )
        show_facts(
            preview,
            "Quote",
            [
                (
                    "what happens",
                    f"you repay {repay} from your free balance; the interest is paid by "
                    f"selling some of the locked alpha, and about {returned} goes back to "
                    "your stake",
                ),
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


@register
@dataclass
class OpenBuyLong(OpenLong):
    """Open a buying long on a subnet. Pass the alpha to lock, or the TAO to borrow.

    A buying long is a long on the alpha price with borrowed TAO. The chain
    locks alpha from the stake on ``hotkey``, takes TAO out of the pool as a
    borrow does, and spends that TAO at once on alpha from the same pool. The
    bought alpha is locked with your alpha. You never receive the TAO. The buy
    pays the normal swap fee.

    ``--alpha`` locks that alpha and borrows the most TAO the cover allows, and
    no more than the lift cap. ``--tao`` borrows that TAO and locks the alpha
    ``quote_open_buy_long`` says the cover needs. Pass one of the two, not
    both. The cover counts the alpha you lock and the alpha the chain takes out
    of the pool with the TAO. The bought alpha does not count towards it.

    ``rate_tolerance`` says how far the pool may move between the quote and the
    open. The open fails with ``SlippageExceeded`` rather than buying less alpha
    than the quote less ``rate_tolerance``. The command keeps the same cushion
    on the collateral, as a borrow does: with ``--tao`` it locks
    ``ceil(least * (1 + rate_tolerance))``, and with ``--alpha`` it borrows the
    most TAO that ``alpha / (1 + rate_tolerance)`` covers. Pass ``--collateral``
    with ``--tao`` to lock your own amount; the command then adds no cushion.

    Interest accrues in every block on the borrowed TAO and is charged on a
    fixed interval. The chain pays it by selling a part of the locked alpha,
    with no swap fee, and burns the TAO. ``close_buy_long`` sells locked alpha
    to put the borrowed TAO back into the pool and returns the rest of the
    alpha to your stake. A buying long gains alpha when the price rises and
    loses alpha when it falls. A buying long whose locked alpha a charge uses
    up defaults, and a buying long that is still open after the longest
    duration (7 days at launch) defaults too: the pool keeps the alpha that pays
    the borrowed TAO and the rest goes back to your stake.

    A coldkey holds at most one buying long on a subnet, next to at most one
    borrow and one short. A plan's ``preview`` holds ``borrowed_tao``,
    ``collateral_alpha``, ``bought_alpha`` and ``min_alpha_out`` as exact
    decimal strings.
    """

    op = "open_buy_long"
    signer = "coldkey"
    wraps = (("Lending", "open_buy_long"),)
    mev_shield_default = True
    cli_example = "btcli lending long open"
    quote_method_name: ClassVar[str] = "quote_open_buy_long"

    netuid: int = field(metadata={"help": "Subnet whose alpha the long buys."})
    hotkey_ss58: str = field(
        metadata={"help": "Hotkey whose stake the alpha is taken from and returned to."}
    )
    tao: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "TAO to borrow. The chain spends it on alpha and locks that alpha. "
                "The command locks the least alpha the cover needs now, plus the "
                "cushion of --rate-tolerance. Pass this or --alpha, not both."
            ),
        },
    )
    alpha: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "Alpha to lock, from the stake on the hotkey. The command borrows "
                "the most TAO this alpha covers with the cushion of --rate-tolerance "
                "to spare, within the lift cap, and buys alpha with it. Pass this or "
                "--tao, not both."
            ),
        },
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": BUY_TOLERANCE_HELP}
    )
    collateral: Optional[Money] = field(default=None, metadata={"help": LONG_COLLATERAL_HELP})

    async def _open_quote(self, substrate) -> dict:
        await self._resolve(substrate)
        return await _quote(
            substrate, self.quote_method, [self.netuid, self._lifted_tao, self._collateral_rao]
        )

    def _min_alpha_out(self, bought: int) -> int:
        return int(bought * (1 - self.rate_tolerance))

    async def _derived_min_alpha_out(self, substrate) -> int:
        return self._min_alpha_out(int((await self._open_quote(substrate))["alpha_bought"]))

    async def build(self, substrate, wallet: Any):
        await self._resolve(substrate)
        return await compose_pinned_call(
            substrate,
            "Lending",
            "open_buy_long",
            dict(
                netuid=self.netuid,
                lifted_tao=self._lifted_tao,
                collateral_alpha=self._collateral_rao,
                hotkey=self.hotkey_ss58,
            ),
            derived={"min_alpha_out": partial(self._derived_min_alpha_out, substrate)},
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await Intent.preflight(self, substrate, dispatch_origin, fee_payer, call=call)
        try:
            quote = await self._open_quote(substrate)
        except (BittensorError, ChainError) as error:
            preview.blocks.append(str(error))
            if isinstance(error, ChainError):
                preview.chain_error = error
            return preview
        borrowed = substrate.balance(self._lifted_tao, 0)
        collateral = substrate.balance(self._collateral_rao, self.netuid)
        bought = substrate.balance(int(quote["alpha_bought"]), self.netuid)
        min_out = substrate.balance(self._min_alpha_out(bought.rao), self.netuid)
        lifted = substrate.balance(int(quote["lifted_alpha"]), self.netuid)
        base_bps, stake, terms = await asyncio.gather(
            _base_rate_bps(substrate, self.netuid, "long"),
            _staked_rao(substrate, self.hotkey_ss58, dispatch_origin, self.netuid),
            _term_facts(substrate, "long"),
        )
        if stake < collateral.rao:
            preview.blocks.append(
                f"the stake on {self.hotkey_ss58} on netuid {self.netuid} is "
                f"{substrate.balance(stake, self.netuid)}; it cannot lock {collateral}"
            )
        covered = self._cover_block(substrate, quote)
        if covered is not None:
            preview.blocks.append(covered)
        show_facts(
            preview,
            "Quote",
            [
                (
                    "what happens",
                    f"the pool lends {borrowed}, which buys about {bought}. That alpha and "
                    f"{collateral} of your stake on {self.hotkey_ss58} stay locked until "
                    "the long closes. The long gains alpha if the alpha price rises",
                ),
                *self._size_facts(substrate, "the pool lends", "most the pool lends"),
                ("from the stake on", self.hotkey_ss58),
                ("the TAO buys", f"~{bought}, locked with your alpha"),
                ("least accepted", str(min_out)),
                ("leaves the pool", f"~{lifted} with the TAO"),
                *_rate_fact(base_bps, "paid by sales of the locked alpha"),
                *terms,
            ],
        )
        preview.preview = {
            "borrowed_tao": _decimal(borrowed),
            "collateral_alpha": _decimal(collateral),
            "bought_alpha": _decimal(bought),
            "min_alpha_out": _decimal(min_out),
            "lifted_alpha": _decimal(lifted),
        }
        return preview

    def summary(self) -> str:
        borrowed = Balance.from_rao(self._lifted_tao) if self._lifted_tao is not None else self.tao
        collateral = (
            Balance.from_rao(self._collateral_rao, self.netuid)
            if self._collateral_rao is not None
            else self.alpha
        )
        against = (
            f"the stake the cover needs on {self.hotkey_ss58}"
            if collateral is None
            else f"{collateral} of stake on {self.hotkey_ss58}"
        )
        return (
            f"buy alpha on netuid {self.netuid} with {borrowed} of borrowed TAO, against "
            f"{against} "
            f"(fails if the buy returns >{self.rate_tolerance:.2%} less)"
        )


@register
@dataclass
class CloseBuyLong(Intent):
    """Close your buying long on a subnet: the locked alpha repays the TAO, and you get the rest.

    Closes the whole buying long; there is no partial close. The chain settles
    the accrued interest by selling a part of the locked alpha, sells more of it
    to put the borrowed TAO back into the pool, puts back the alpha it took out
    of the pool at the open, and returns what is left of the locked alpha to
    your stake on the hotkey it came from. Both sales pay no swap fee.

    The close takes no TAO from the free balance. It fails with
    ``CloseInsolvent`` when the locked alpha does not sell for the borrowed TAO;
    such a buying long stays open until the price rises enough, or until it
    defaults. The ``quote_close_buy_long`` read gives the amounts now. A plan's
    ``preview`` holds ``interest_tao``, ``interest_alpha_sold``, ``repay_tao``,
    ``repay_alpha_sold`` and ``collateral_returned_alpha`` as exact decimal
    strings.
    """

    op = "close_buy_long"
    signer = "coldkey"
    wraps = (("Lending", "close_buy_long"),)
    mev_shield_default = True
    cli_example = "btcli lending long close"

    netuid: int = field(metadata={"help": "Subnet of the buying long to close."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.Lending.close_buy_long(netuid=self.netuid))

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote = await _quote(
            substrate, LendingRuntimeApi.quote_close_buy_long, [dispatch_origin, self.netuid]
        )
        interest = substrate.balance(int(quote["interest_burned"]), 0)
        interest_sold = substrate.balance(int(quote["interest_alpha_sold"]), self.netuid)
        repay = substrate.balance(int(quote["lifted_tao"]), 0)
        repay_sold = substrate.balance(int(quote["alpha_sold"]), self.netuid)
        returned = substrate.balance(int(quote["collateral_returned"]), self.netuid)
        show_facts(
            preview,
            "Quote",
            [
                (
                    "what happens",
                    "the chain sells some of the locked alpha to repay the borrowed TAO and "
                    f"the interest; about {returned} goes back to your stake. Nothing is "
                    "taken from your free balance",
                ),
                ("the pool gets back", f"{repay}, by a sale of ~{repay_sold} of locked alpha"),
                ("interest", f"~{interest}, paid by a sale of ~{interest_sold} of locked alpha"),
                ("back to stake", f"~{returned}"),
            ],
        )
        preview.preview = {
            "interest_tao": _decimal(interest),
            "interest_alpha_sold": _decimal(interest_sold),
            "repay_tao": _decimal(repay),
            "repay_alpha_sold": _decimal(repay_sold),
            "collateral_returned_alpha": _decimal(returned),
        }
        return preview

    def summary(self) -> str:
        return f"close the buying long on netuid {self.netuid}"
