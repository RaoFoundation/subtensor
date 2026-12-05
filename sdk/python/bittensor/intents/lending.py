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
from ._money import UNBOUNDED, Money, Spend, alpha_amount, tao_amount
from .base import Intent, IntentPreflight
from .registry import register
from .staking import DEFAULT_RATE_TOLERANCE, _check_rate_tolerance

SHORT_NETUID_HELP = "Subnet whose alpha the short borrows and sells."
LONG_NETUID_HELP = "Subnet whose pool the long borrows TAO from."
BUY_TOLERANCE_HELP = (
    "Most the buy may return below the quote, as a fraction (0.05 = 5%). "
    "The open fails with `SlippageExceeded` instead of buying less alpha."
)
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

    The chain mints ``alpha`` and sells it into the subnet pool. The command
    reads ``quote_open_short`` and locks the least TAO collateral that quote
    says the cover needs, to the rao. It does not ask for a collateral amount.
    The TAO the sale pays (the proceeds) is locked with that collateral. The
    short owes the alpha back: ``close_short`` buys it back with the locked TAO
    and refunds the rest. The short gains when the alpha price falls and loses
    when it rises.

    The collateral and the proceeds together must reach the cover, a multiple
    of the short's size at the price before the sale (4 times at launch). The
    collateral is fixed at the open: there is no top-up.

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
    cli_example = "btcli lending short open"

    netuid: int = field(metadata={"help": SHORT_NETUID_HELP})
    alpha: Money = field(
        metadata={
            "help": (
                "Alpha to sell. The chain mints it and sells it into the pool. "
                "The command locks the least TAO collateral the cover needs."
            ),
        }
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": SHORT_TOLERANCE_HELP}
    )

    def __post_init__(self):
        self.alpha = alpha_amount(self.alpha, self.netuid)
        self._collateral_rao: Optional[int] = None
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _quote(self, substrate):
        return _quote(substrate, LendingRuntimeApi.quote_open_short, [self.netuid, self.alpha.rao])

    async def _collateral(self, substrate) -> int:
        """The least TAO collateral, in rao, from the chain's open quote."""
        if self._collateral_rao is None:
            quote = await self._quote(substrate)
            self._collateral_rao = int(quote["min_collateral"])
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
        quote, base_bps, free = await asyncio.gather(
            self._quote(substrate),
            _base_rate_bps(substrate, self.netuid, "short"),
            _free_rao(substrate, dispatch_origin),
        )
        proceeds = substrate.balance(int(quote["proceeds"]), 0)
        cover = substrate.balance(int(quote["cover"]), 0)
        collateral = substrate.balance(await self._collateral(substrate), 0)
        min_out = substrate.balance(self._min_tao_out(proceeds.rao), 0)
        if free < collateral.rao:
            preview.blocks.append(
                f"the free balance {substrate.balance(free, 0)} cannot pay the "
                f"{collateral} of collateral this short needs"
            )
        show_facts(
            preview,
            "Quote",
            [
                ("you sell", str(self.alpha)),
                ("least collateral", f"{collateral} (cover {cover})"),
                ("sale pays", f"~{proceeds}"),
                ("least accepted", str(min_out)),
                *_rate_fact(base_bps, "taken from the collateral"),
            ],
        )
        preview.preview = {
            "proceeds_tao": _decimal(proceeds),
            "min_tao_out": _decimal(min_out),
            "cover_tao": _decimal(cover),
            "min_collateral_tao": _decimal(collateral),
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
    """Open a long on a subnet. Pass the alpha to lock, or the TAO to borrow.

    ``--alpha`` locks that alpha from the stake on ``hotkey`` and borrows the
    most TAO the cover allows, and no more than the lift cap (the borrowed TAO
    of the subnet's longs may be at most the configured share of the pool TAO
    after the lift). ``--tao`` borrows that TAO and locks the least alpha
    ``quote_open_long`` says the cover needs. Pass one of the two, not both.
    The chain takes alpha out of the pool with the TAO, in the pool's own
    ratio, so the price does not move. The long owes the TAO back:
    ``close_long`` repays it and returns the collateral to the same stake.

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
                "locks the least alpha the cover needs. Pass this or --alpha, not both."
            ),
        },
    )
    alpha: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "Alpha to lock, from the stake on the hotkey. The command borrows "
                "the most TAO this alpha can, within the lift cap. Pass this or --tao, "
                "not both."
            ),
        },
    )

    def __post_init__(self):
        if (self.tao is None) == (self.alpha is None):
            raise ValueError("pass --tao or --alpha, not both")
        if self.tao is not None:
            self.tao = tao_amount(self.tao)
        if self.alpha is not None:
            self.alpha = alpha_amount(self.alpha, self.netuid)
        self._lifted_tao: Optional[int] = None
        self._collateral_rao: Optional[int] = None

    async def _resolve(self, substrate) -> None:
        """Fill the borrowed TAO and the locked alpha from the chain's quote."""
        if self._lifted_tao is not None:
            return
        if self.tao is not None:
            lifted = self.tao.rao
            collateral = await least_long_collateral(
                substrate, self.netuid, lifted, self.quote_method
            )
            if collateral is None:
                raise BittensorError(
                    f"no collateral covers a loan of {self.tao} on netuid {self.netuid}"
                )
        else:
            collateral = self.alpha.rao
            lifted = await most_borrowable_tao(
                substrate, self.netuid, collateral, self.quote_method
            )
            if lifted <= 0:
                raise BittensorError(
                    f"{self.alpha} on netuid {self.netuid} cannot borrow: the cover or "
                    "the lift cap leaves no loan"
                )
        self._lifted_tao = lifted
        self._collateral_rao = collateral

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
            return preview
        borrowed = substrate.balance(self._lifted_tao, 0)
        collateral = substrate.balance(self._collateral_rao, self.netuid)
        base_bps, stake = await asyncio.gather(
            _base_rate_bps(substrate, self.netuid, "long"),
            _staked_rao(substrate, self.hotkey_ss58, dispatch_origin, self.netuid),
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
        if self.tao is not None:
            headline = [("you borrow", str(borrowed)), ("least collateral", str(collateral))]
        else:
            headline = [("you lock", str(collateral)), ("most you can borrow", str(borrowed))]
        show_facts(
            preview,
            "Quote",
            [
                *headline,
                ("from the stake on", self.hotkey_ss58),
                ("leaves the pool", f"~{lifted} with the TAO"),
                *_rate_fact(base_bps, "paid by sales of the collateral"),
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
        return (
            f"borrow {borrowed} on netuid {self.netuid} against {collateral} "
            f"of stake on {self.hotkey_ss58}"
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
    no more than the lift cap. ``--tao`` borrows that TAO and locks the least
    alpha ``quote_open_buy_long`` says the cover needs. Pass one of the two, not
    both. The cover counts the alpha you lock and the alpha the chain takes out
    of the pool with the TAO. The bought alpha does not count towards it.

    The open fails rather than buying less alpha than the quote less
    ``rate_tolerance``.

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
                "The command locks the least alpha the cover needs. Pass this or "
                "--alpha, not both."
            ),
        },
    )
    alpha: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "Alpha to lock, from the stake on the hotkey. The command borrows "
                "the most TAO this alpha can, within the lift cap, and buys alpha "
                "with it. Pass this or --tao, not both."
            ),
        },
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": BUY_TOLERANCE_HELP}
    )

    def __post_init__(self):
        super().__post_init__()
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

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
            return preview
        borrowed = substrate.balance(self._lifted_tao, 0)
        collateral = substrate.balance(self._collateral_rao, self.netuid)
        bought = substrate.balance(int(quote["alpha_bought"]), self.netuid)
        min_out = substrate.balance(self._min_alpha_out(bought.rao), self.netuid)
        lifted = substrate.balance(int(quote["lifted_alpha"]), self.netuid)
        base_bps, stake = await asyncio.gather(
            _base_rate_bps(substrate, self.netuid, "long"),
            _staked_rao(substrate, self.hotkey_ss58, dispatch_origin, self.netuid),
        )
        if stake < collateral.rao:
            preview.blocks.append(
                f"the stake on {self.hotkey_ss58} on netuid {self.netuid} is "
                f"{substrate.balance(stake, self.netuid)}; it cannot lock {collateral}"
            )
        if self.tao is not None:
            headline = [("the pool lends", str(borrowed)), ("least alpha to lock", str(collateral))]
        else:
            headline = [("you lock", str(collateral)), ("most the pool lends", str(borrowed))]
        show_facts(
            preview,
            "Quote",
            [
                *headline,
                ("from the stake on", self.hotkey_ss58),
                ("the TAO buys", f"~{bought}, locked with your alpha"),
                ("least accepted", str(min_out)),
                ("leaves the pool", f"~{lifted} with the TAO"),
                *_rate_fact(base_bps, "paid by sales of the locked alpha"),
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
        return (
            f"buy alpha on netuid {self.netuid} with {borrowed} of borrowed TAO, against "
            f"{collateral} of stake on {self.hotkey_ss58} "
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
