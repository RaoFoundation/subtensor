"""Canonical rails intents: tUSD, the tUSD/TAO pool, and payments out to a spoke."""

from __future__ import annotations

from dataclasses import dataclass, field
from fractions import Fraction
from typing import Any, ClassVar, Optional

from .._generated import calls, constants
from .._generated import storage as st
from .._generated.runtime_apis import LiquidityBookApi, RailsApi
from ..balance import Balance
from ..result import BittensorError, chain_error_from_dispatch
from ._money import (
    ALL,
    UNBOUNDED,
    Money,
    Spend,
    tao_amount,
    tusd_amount,
    tusd_from_units,
    tusd_units,
)
from .base import Intent, IntentPreflight
from .registry import register
from .staking import DEFAULT_RATE_TOLERANCE, _check_rate_tolerance

RATE_TOLERANCE_HELP = (
    "Maximum fall of what you receive below the current quote, as a fraction (0.05 = 5%)."
)

# The assets of the rails on Bittensor, as a person names them.
TAO = "tao"
TUSD = "tusd"
# What a payment through a bridge can deliver on its spoke.
STABLE = "stable"
ALPHA = "alpha"
BASKET = "basket"


def _asset(value: str, label: str, allowed: tuple[str, ...]) -> str:
    asset = str(value).strip().lower()
    if asset not in allowed:
        raise BittensorError(f"{label} is one of {', '.join(allowed)}; got {value!r}.")
    return asset


def _positive_tusd(value: Money, label: str) -> str:
    amount = tusd_amount(value)
    if not tusd_units(amount):
        raise BittensorError(f"{label}: the tUSD amount must be above 0")
    return amount


def _positive_tao(value: Money, label: str) -> Balance:
    amount = tao_amount(value)
    if not amount.rao:
        raise BittensorError(f"{label}: the TAO amount must be above 0")
    return amount


# The most bins that one `LiquidityBook.remove_liquidity` redeems (`MaxBinsPerCall`).
MAX_REMOVED_BINS = 64


def _less(amount: int, tolerance: float) -> int:
    return int(amount * (1 - tolerance))


def _tusd_text(units: int) -> str:
    return f"{tusd_from_units(units)} tUSD"


@register
@dataclass
class TransferTusd(Intent):
    """Transfer tUSD from the coldkey to a destination address.

    tUSD is the chain's dollar: bridges mint it one for one against a
    stablecoin they lock on another chain. A transfer is irreversible. An
    account holds no tUSD or at least 0.01, so a transfer that would leave less
    than that on either side fails: send the whole balance instead.
    """

    op = "transfer_tusd"

    def affects_all_subnets(self) -> bool:
        # The canonical pool and tUSD belong to no subnet, and an exit leaves the chain:
        # a subnet allowlist does not allow them (`allowGlobal` in TypeScript).
        return True

    signer = "coldkey"
    wraps = (("Tusd", "transfer"),)

    dest_ss58: str = field(metadata={"help": "Destination account that receives the tUSD."})
    amount_tusd: Money = field(metadata={"help": "tUSD sent."})

    def __post_init__(self):
        self.amount_tusd = _positive_tusd(self.amount_tusd, self.op)

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.Tusd.transfer(dest=self.dest_ss58, amount=tusd_units(self.amount_tusd))
        )

    async def blocks(self, substrate, signer_address: str) -> list[str]:
        held = int(await substrate.query(*st.Tusd.Balances, [signer_address]) or 0)
        if tusd_units(self.amount_tusd) > held:
            return [f"the account holds {_tusd_text(held)}"]
        return []

    def summary(self) -> str:
        return f"transfer {self.amount_tusd} tUSD to {self.dest_ss58}"

    def spend(self) -> Spend:
        # tUSD leaves the signer; a TAO spend cap cannot bound it.
        return UNBOUNDED


@register
@dataclass
class SwapPool(Intent):
    """Swap between tUSD and TAO in the canonical pool.

    Sells ``amount`` of ``sell`` (``tusd`` or ``tao``) for the other asset at
    the pool's price, less its fee, which stays in the pool for its liquidity
    providers. Fails rather than receiving less than the current quote less
    ``rate_tolerance``. The pool caps one swap at a fraction of its depth and
    rate-limits each direction, so a large amount may need several swaps. A
    plan's ``preview`` holds the quote as ``receive`` and ``minimum``.
    """

    op = "swap_pool"

    def affects_all_subnets(self) -> bool:
        # The canonical pool and tUSD belong to no subnet, and an exit leaves the chain:
        # a subnet allowlist does not allow them (`allowGlobal` in TypeScript).
        return True

    signer = "coldkey"
    wraps = (("LiquidityBook", "swap_tusd_for_tao"), ("LiquidityBook", "swap_tao_for_tusd"))
    mev_shield_default = True

    sell: str = field(metadata={"help": "The asset sold: tusd or tao."})
    amount: Money = field(metadata={"help": "How much of the sold asset."})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        self.sell = _asset(self.sell, "sell", (TUSD, TAO))
        if self.sell == TAO:
            self.amount = _positive_tao(self.amount, self.op)
        else:
            self.amount = _positive_tusd(self.amount, self.op)
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _amount_in(self) -> int:
        return self.amount.rao if self.sell == TAO else tusd_units(self.amount)

    async def _quote(self, substrate) -> int:
        method = (
            LiquidityBookApi.quote_tao_for_tusd
            if self.sell == TAO
            else LiquidityBookApi.quote_tusd_for_tao
        )
        quote = await substrate.runtime_call(*method, [self._amount_in()])
        if quote is None:
            raise BittensorError("the pool cannot make this swap: it is empty, or pays nothing")
        return int(quote)

    def _out_text(self, units: int) -> str:
        return _tusd_text(units) if self.sell == TAO else str(Balance.from_rao(units))

    async def build(self, substrate, wallet: Any):
        min_out = _less(await self._quote(substrate), self.rate_tolerance)
        call = (
            calls.LiquidityBook.swap_tao_for_tusd(amount_in=self._amount_in(), min_out=min_out)
            if self.sell == TAO
            else calls.LiquidityBook.swap_tusd_for_tao(amount_in=self._amount_in(), min_out=min_out)
        )
        return await substrate.compose(call)

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        quote = await self._quote(substrate)
        sent = _sent_min_out(call)
        minimum = _less(quote, self.rate_tolerance) if sent is None else sent
        preview.facts = [
            ("receive", f"~{self._out_text(quote)}"),
            ("minimum", self._out_text(minimum)),
            *preview.facts,
        ]
        preview.facts_title = "Quote"
        preview.preview = {
            "receive": tusd_from_units(quote)
            if self.sell == TAO
            else format(Balance.from_rao(quote).decimal, "f"),
            "minimum": tusd_from_units(minimum)
            if self.sell == TAO
            else format(Balance.from_rao(minimum).decimal, "f"),
        }
        return preview

    async def blocks(self, substrate, signer_address: str) -> list[str]:
        # The chain refuses a swap while the pool is stopped; its quote does not say so.
        if not await substrate.query(*st.LiquidityBook.Enabled):
            return ["the pool is disabled"]
        return []

    def summary(self) -> str:
        sold = str(self.amount) if self.sell == TAO else f"{self.amount} tUSD"
        bought = "tUSD" if self.sell == TAO else "TAO"
        return (
            f"swap {sold} for {bought} in the canonical pool"
            f" (fails if the quote falls >{self.rate_tolerance:.2%})"
        )

    def spend(self) -> Spend:
        return self.amount if self.sell == TAO else UNBOUNDED


@register
@dataclass
class AddPoolLiquidity(Intent):
    """Add TAO and tUSD to the canonical pool, spread over bins around the price.

    The pool is a Liquidity Book: each bin holds liquidity at one price. The
    tUSD goes evenly into the ``bins`` bins below the price, and the TAO
    evenly into the ``bins`` bins above it, so both sides earn the swap fees
    as the price moves through them. Fails if the price moved at all before
    the deposit lands: the bins are placed about the price that was read, and
    a TAO bin that the price reached would take the wrong side. The first
    deposit of the pool opens it at the oracle's price; any account may make
    it, with a raw ``LiquidityBook.add_liquidity`` call, since this intent
    places its bins about a price that the pool does not have yet. Each bin
    must be worth at least $10 (``MIN_BIN_VALUE``).
    """

    op = "add_pool_liquidity"

    def affects_all_subnets(self) -> bool:
        # The canonical pool and tUSD belong to no subnet, and an exit leaves the chain:
        # a subnet allowlist does not allow them (`allowGlobal` in TypeScript).
        return True

    signer = "coldkey"
    wraps = (("LiquidityBook", "add_liquidity"),)

    amount_tao: Money = field(metadata={"help": "TAO to add, above the price."})
    amount_tusd: Money = field(metadata={"help": "tUSD to add, below the price."})
    bins: int = field(
        default=10, metadata={"help": "Bins on each side of the price to spread over (1-32)."}
    )

    def __post_init__(self):
        self.amount_tao = _positive_tao(self.amount_tao, self.op)
        self.amount_tusd = _positive_tusd(self.amount_tusd, self.op)
        if not 1 <= int(self.bins) <= 32:
            raise BittensorError(f"bins is from 1 to 32; got {self.bins!r}.")
        self.bins = int(self.bins)

    def _deposits(self, active: int) -> list[dict]:
        tao, tusd, n = self.amount_tao.rao, tusd_units(self.amount_tusd), self.bins
        below = [
            {"id": active - n + i, "tao": 0, "tusd": tusd // n + (1 if i < tusd % n else 0)}
            for i in range(n)
        ]
        above = [
            {"id": active + 1 + i, "tao": tao // n + (1 if i < tao % n else 0), "tusd": 0}
            for i in range(n)
        ]
        return [d for d in below + above if d["tao"] or d["tusd"]]

    async def build(self, substrate, wallet: Any):
        active = int(await substrate.query(*st.LiquidityBook.ActiveId) or 0)
        if not active:
            raise BittensorError(
                "the pool is empty: its first deposit opens it at the oracle's price; "
                "make it with a raw LiquidityBook.add_liquidity call"
            )
        return await substrate.compose(
            calls.LiquidityBook.add_liquidity(
                bins=self._deposits(active), expected_active=active, max_drift=0
            )
        )

    async def blocks(self, substrate, signer_address: str) -> list[str]:
        held = int(await substrate.query(*st.Tusd.Balances, [signer_address]) or 0)
        if not await substrate.query(*st.LiquidityBook.Enabled):
            return ["the pool is disabled"]
        if tusd_units(self.amount_tusd) > held:
            return [f"the account holds {_tusd_text(held)}"]
        return []

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        # The chain refuses a position worth less than $10 in a bin, at the lower of its
        # price and the market's. A top-up of a position that is worth that already is
        # fine, so a small part per bin is a warning, not a block.
        notes = list(await super().warnings(substrate, signer_address))
        tusd_bin = tusd_units(self.amount_tusd) // self.bins
        if 0 < tusd_bin < MIN_BIN_VALUE:
            notes.append(
                f"each tUSD bin gets {_tusd_text(tusd_bin)}: the chain refuses it unless "
                "the position in the bin is worth $10 with it"
            )
        price = await substrate.runtime_call(*LiquidityBookApi.spot_price, [])
        tao_bin = self.amount_tao.rao // self.bins
        worth = tao_bin * int(price) // 10**9 if price is not None else None
        if worth is not None and tao_bin and worth < MIN_BIN_VALUE:
            notes.append(
                f"each TAO bin gets {_tusd_text(worth)} of TAO: the chain refuses it unless "
                "the position in the bin is worth $10 with it"
            )
        return notes

    def summary(self) -> str:
        return (
            f"add {self.amount_tao} and {self.amount_tusd} tUSD to the canonical pool, "
            f"over {self.bins} bins on each side of the price"
        )

    def spend(self) -> Spend:
        # tUSD leaves the signer too: a TAO spend cap cannot bound it.
        if tusd_units(self.amount_tusd):
            return UNBOUNDED
        return self.amount_tao


def _sent_min_out(call) -> Optional[int]:
    """The `min_out` that a composed call carries, if it can be read: the preview shows
    what the transaction will hold, not a second quote's minimum."""
    value = getattr(call, "value", call)
    if not isinstance(value, dict):
        return None
    for arg in value.get("call_args") or []:
        if isinstance(arg, dict) and arg.get("name") == "min_out":
            try:
                return int(arg["value"])
            except (TypeError, ValueError, KeyError):
                return None
    return None


# The virtual shares of every bin of the pool: a bin pays out as if they were held too.
VIRTUAL_SHARES = 1_000_000
# The least a position in a bin is worth, in tUSD units (`pallet_liquidity_book::MIN_BIN_VALUE`).
MIN_BIN_VALUE = 10_000_000_000


@register
@dataclass
class RemovePoolLiquidity(Intent):
    """Redeem liquidity of the canonical pool for TAO and tUSD.

    Redeems ``part`` of the shares in every bin where the account has them
    (``all``, or a fraction such as 0.5), and pays their part of what each
    bin holds, which includes the swap fees earned there. Open even while the
    pool is disabled. Fails rather than receiving less of either asset than
    the bins now give, less ``rate_tolerance``.
    """

    op = "remove_pool_liquidity"

    def affects_all_subnets(self) -> bool:
        # The canonical pool and tUSD belong to no subnet, and an exit leaves the chain:
        # a subnet allowlist does not allow them (`allowGlobal` in TypeScript).
        return True

    signer = "coldkey"
    wraps = (("LiquidityBook", "remove_liquidity"),)

    part: str = field(
        default=ALL, metadata={"help": "What part of the liquidity to redeem: all, or 0 to 1."}
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        text = str(self.part).strip().lower()
        if text != ALL:
            try:
                value = float(text)
            except ValueError:
                value = -1.0
            if not 0 < value <= 1:
                raise BittensorError(f"part is 'all' or a fraction above 0 up to 1; got {text!r}.")
        self.part = text
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _fraction(self) -> Fraction:
        # Exact: a float of the part rounds a large share count up past what is held.
        return Fraction(1) if self.part == ALL else Fraction(self.part)

    async def _positions(self, substrate, holder: str) -> list[tuple[int, int, int, int]]:
        """(bin, shares to redeem, tao they redeem, tusd they redeem)."""
        out = []
        for key, shares in await substrate.query_map(*st.LiquidityBook.Positions, [holder]):
            shares = int(shares or 0)
            if not shares:
                continue
            bin_id = int(key[-1] if isinstance(key, (list, tuple)) else key)
            fraction = self._fraction()
            take = min(shares, shares * fraction.numerator // fraction.denominator)
            record = await substrate.query(*st.LiquidityBook.Bins, [bin_id])
            total = int(record["shares"]) if record else 0
            if not take or not total:
                continue
            out.append(
                (
                    bin_id,
                    take,
                    int(record["tao"]) * take // (total + VIRTUAL_SHARES),
                    int(record["tusd"]) * take // (total + VIRTUAL_SHARES),
                )
            )
        return out

    async def _removals(self, substrate, holder: str) -> list[tuple[list, int, int, int]]:
        """(chunk, min_tao, min_tusd, tusd the chunk redeems), one per call.

        One call redeems at most MAX_REMOVED_BINS bins: more go as several calls in one
        batch, all or none, so that no position is left behind. A call pays its tUSD only
        if the account then holds at least `Tusd.MinBalance`; below that the pool keeps
        it, and a tUSD minimum would fail the call every time. Such a call asks for no
        tUSD. The calls run in order, so each counts what the earlier ones surely paid.
        """
        positions = await self._positions(substrate, holder)
        held = int(await substrate.query(*st.Tusd.Balances, [holder]) or 0)
        least = int(await substrate.constant(*constants.Tusd.MinBalance) or 0)
        out = []
        for start in range(0, len(positions), MAX_REMOVED_BINS):
            chunk = positions[start : start + MAX_REMOVED_BINS]
            tusd = sum(p[3] for p in chunk)
            min_tusd = _less(tusd, self.rate_tolerance)
            # Any payout of at least `min_tusd` arrives only if held + min_tusd reaches
            # the minimum; else a payout between the two would stay in the pool.
            if min_tusd and held + min_tusd < least:
                min_tusd = 0
            held += min_tusd
            out.append(
                (chunk, _less(sum(p[2] for p in chunk), self.rate_tolerance), min_tusd, tusd)
            )
        return out

    async def build(self, substrate, wallet: Any):
        removals = await self._removals(substrate, self.coldkey_address(wallet))
        if not removals:
            raise BittensorError("there is no liquidity to redeem")
        composed = []
        for chunk, min_tao, min_tusd, _ in removals:
            composed.append(
                await substrate.compose(
                    calls.LiquidityBook.remove_liquidity(
                        bins=[(bin_id, shares) for bin_id, shares, _, _ in chunk],
                        min_tao=min_tao,
                        min_tusd=min_tusd,
                    )
                )
            )
        if len(composed) == 1:
            return composed[0]
        return await substrate.compose(calls.Utility.batch_all(calls=composed))

    async def blocks(self, substrate, signer_address: str) -> list[str]:
        if not await self._positions(substrate, signer_address):
            return ["the account has no liquidity in the pool"]
        return []

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        kept = sum(
            tusd
            for _, _, min_tusd, tusd in await self._removals(substrate, signer_address)
            if tusd and not min_tusd
        )
        if not kept:
            return []
        return [
            f"~{_tusd_text(kept)} of the payout may stay in the pool: the pool pays no tUSD "
            "that would leave the account below the tUSD minimum balance (Tusd.MinBalance), "
            "so no tUSD minimum is set for it"
        ]

    def summary(self) -> str:
        part = "all" if self.part == ALL else f"{float(self._fraction()):.0%}"
        return (
            f"redeem {part} of the liquidity in the canonical pool"
            f" (fails if the payout falls >{self.rate_tolerance:.2%})"
        )


@register
@dataclass
class BridgeOut(Intent):
    """Pay TAO or tUSD on Bittensor for an asset delivered on another chain.

    Pays ``amount`` of ``pay_with`` (``tusd`` or ``tao``) and has the bridge
    deliver ``receive`` to ``to_address`` on its chain: ``stable`` (the
    stablecoin the bridge locked, one for one against the tUSD left after the
    chain's fee), ``tao``
    (sTAO, a share of the TAO vault that grows with its root yield: worth
    more than one TAO once the vault has earned), ``alpha`` (the
    alpha token of ``netuid``, a share of the stake the hub holds at the
    subnet's index hotkey) or ``basket`` (the token of the validator basket
    ``basket``, a share of TAO staked on root at the basket's validators). TAO
    and tUSD trade through the canonical pool on
    the way when the route needs it. The payment settles in this extrinsic or
    fails as a whole; the asset arrives on the other chain once the bridge has
    relayed the hub's message, usually within a minute. A bridge releases only
    the stablecoin it brought in. Fails rather than delivering less than the
    current quote less ``rate_tolerance``. With ``stable``, ``coin`` names the
    stablecoin by its place in the vault's list (1 is the first); 0 pays in the
    coin that the recipient chose at the vault. The protocol pays to deliver
    the hub's message. tUSD paid for ``stable`` is a leg of a round trip
    through tUSD: the hub keeps the chain's fee of it for the treasury of the
    rails (``Rails.TusdFee``, 10 basis points unless root set another), as it
    does of a deposit of the stablecoin for tUSD. No other route pays it. A
    plan's ``preview`` holds the quote, which is net of the fee, as ``receive``
    and ``minimum``, in units of the delivered asset.
    """

    op = "bridge_out"

    def affects_all_subnets(self) -> bool:
        # The canonical pool and tUSD belong to no subnet, and an exit leaves the chain:
        # a subnet allowlist does not allow them (`allowGlobal` in TypeScript).
        return True

    signer = "coldkey"
    wraps = (("Rails", "bridge_out"),)
    mev_shield_default = True

    bridge: int = field(metadata={"help": "Id of the bridge: 8453 is Base."})
    pay_with: str = field(metadata={"help": "The asset paid: tusd or tao."})
    amount: Money = field(metadata={"help": "How much of it."})
    receive: str = field(metadata={"help": "What is delivered: stable, tao, alpha or basket."})
    to_address: str = field(metadata={"help": "0x address on the bridge's chain that receives it."})
    netuid: Optional[int] = field(
        default=None, metadata={"help": "Subnet of the alpha token, with --receive alpha."}
    )
    basket: Optional[int] = field(
        default=None, metadata={"help": "Id of the validator basket, with --receive basket."}
    )
    coin: int = field(
        default=0,
        metadata={
            "help": "With --receive stable: the vault's coin to pay in, from 1; 0 for the "
            "recipient's choice."
        },
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    all_amount_fields: ClassVar[tuple[str, ...]] = ()

    def __post_init__(self):
        self.pay_with = _asset(self.pay_with, "pay_with", (TUSD, TAO))
        self.receive = _asset(self.receive, "receive", (STABLE, TAO, ALPHA, BASKET))
        if self.pay_with == TAO:
            self.amount = _positive_tao(self.amount, self.op)
        else:
            self.amount = _positive_tusd(self.amount, self.op)
        if (self.receive == ALPHA) != (self.netuid is not None):
            raise BittensorError("bridge_out: give netuid with receive=alpha, and only then")
        if (self.receive == BASKET) != (self.basket is not None):
            raise BittensorError("bridge_out: give basket with receive=basket, and only then")
        address = str(self.to_address).strip()
        if not (address.startswith("0x") and len(address) == 42):
            raise BittensorError(f"to_address is a 0x address of 20 bytes; got {address!r}.")
        try:
            value = int(address, 16)
        except ValueError:
            raise BittensorError(f"to_address is not hex: {address!r}.") from None
        if value == 0:
            raise BittensorError("to_address is the zero address: nothing can be paid to it.")
        self.to_address = address.lower()
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def _amount(self) -> int:
        return self.amount.rao if self.pay_with == TAO else tusd_units(self.amount)

    def _source(self) -> str:
        return "Tao" if self.pay_with == TAO else "Tusd"

    def _destination(self) -> dict:
        if self.receive == STABLE:
            return {"Stable": {"to": self.to_address, "coin": int(self.coin)}}
        if self.receive == TAO:
            return {"Tao": {"to": self.to_address}}
        if self.receive == BASKET:
            return {"Basket": {"basket": self.basket, "to": self.to_address}}
        return {"Alpha": {"netuid": self.netuid, "to": self.to_address}}

    async def _quote(self, substrate, payer: str) -> int:
        quote = await substrate.runtime_call(
            *RailsApi.quote_bridge_out,
            [payer, self.bridge, self._source(), self._amount(), self._destination()],
        )
        if "Err" in quote:
            raise chain_error_from_dispatch(quote["Err"])
        return int(quote["Ok"])

    def _out_text(self, units: int) -> str:
        if self.receive == STABLE:
            return f"{tusd_from_units(units)} of the stablecoin"
        if self.receive == TAO:
            return f"{Balance.from_rao(units)} of canonical TAO"
        if self.receive == BASKET:
            return f"{tusd_from_units(units)} of the token of basket {self.basket}"
        return f"{tusd_from_units(units)} of the netuid {self.netuid} alpha token"

    async def build(self, substrate, wallet: Any):
        quote = await self._quote(substrate, self.coldkey_address(wallet))
        return await substrate.compose(
            calls.Rails.bridge_out(
                bridge=self.bridge,
                source=self._source(),
                amount=self._amount(),
                destination=self._destination(),
                min_out=_less(quote, self.rate_tolerance),
            )
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        try:
            quote = await self._quote(substrate, dispatch_origin)
        except BittensorError as error:
            preview.blocks.append(f"the hub would refuse this payment: {error}")
            return preview
        sent = _sent_min_out(call)
        minimum = _less(quote, self.rate_tolerance) if sent is None else sent
        preview.facts = [
            ("receive", f"~{self._out_text(quote)}"),
            ("minimum", self._out_text(minimum)),
            ("to", self.to_address),
            *preview.facts,
        ]
        preview.facts_title = "Quote"
        preview.preview = {
            "receive": tusd_from_units(quote),
            "minimum": tusd_from_units(minimum),
        }
        return preview

    def summary(self) -> str:
        paid = str(self.amount) if self.pay_with == TAO else f"{self.amount} tUSD"
        bought = {
            STABLE: "the stablecoin",
            TAO: "canonical TAO",
            ALPHA: f"the netuid {self.netuid} alpha token",
            BASKET: f"the token of validator basket {self.basket}",
        }[self.receive]
        return (
            f"pay {paid} for {bought} at {self.to_address} through bridge {self.bridge}"
            f" (fails if the quote falls >{self.rate_tolerance:.2%})"
        )

    def touches_netuids(self) -> list[int]:
        return [] if self.netuid is None else [self.netuid]

    def spend(self) -> Spend:
        return self.amount if self.pay_with == TAO else UNBOUNDED
