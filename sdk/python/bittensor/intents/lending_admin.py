"""Lending intents of the chain's root: the two switches and the parameter groups.

Each intent builds the inner call the chain accepts from its root origin only.
``Executor`` nests it in ``Sudo.sudo`` from ``origin = "root"``. Every intent here
declares the ``lending_params`` read as its ``verify`` read.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, ClassVar, Optional

from .._generated import calls, constants
from .._generated.runtime_apis import LendingRuntimeApi
from ..balance import Balance
from ..result import BittensorError
from ..settings import RAO_PER_TAO
from ._money import Money, tao_amount
from .base import Intent, IntentPreflight
from .lending import lending_runtime_call, show_facts
from .registry import register

UNCHANGED_HELP = "Omit to keep the value in force."

# Bounds of each root parameter, as `validate` has them in
# pallets/lending/src/params.rs. A value outside them fails on chain with
# `InvalidParams`, which does not name the field; checking here does.
SHORT_PARAM_BOUNDS = {
    "cover_bps": (10_000, 100_000),
    "max_short_share_bps": (1, 10_000),
    "max_short_duration_blocks": (7_200, 2_628_000),
}
LONG_PARAM_BOUNDS = {
    "dump_cover_bps": (0, 100_000),
    "max_long_share_bps": (1, 10_000),
    "max_long_duration_blocks": (7_200, 2_628_000),
}
LENDING_PARAM_BOUNDS = {
    "min_notional": (RAO_PER_TAO // 10, 10_000 * RAO_PER_TAO),
    "apr_bps": (1, 10_000),
    "yield_margin_bps": (0, 10_000),
    "rate_cap_bps": (1, 1_000_000),
    "rate_delay_blocks": (0, 216_000),
    "charge_interval_blocks": (1, 7_200),
}
WORK_BUDGET_BOUNDS = {
    "max_charges_per_block": (1, 2**32 - 1),
    "max_expiries_per_block": (1, 2**32 - 1),
}


class _SetSwitch(Intent):
    """A root switch of one side: it stops or allows new opens only."""

    signer = "coldkey"
    origin = "root"
    verify = "lending_params"
    side: ClassVar[str]

    enabled: bool

    def summary(self) -> str:
        return f"{'allow' if self.enabled else 'stop'} the opening of {self.side}"


@register
@dataclass
class SetShortingEnabled(_SetSwitch):
    """Allow or stop the opening of shorts (root only).

    Sets the ``IsShortingEnabled`` switch, which is off at launch. The switch
    stops new shorts only: open shorts still close, pay interest, default,
    expire and settle while it is off. Verify the effect afterwards with the
    ``lending_params`` read (``shorting_enabled``).
    """

    op = "set_shorting_enabled"
    wraps = (("Lending", "set_is_shorting_enabled"), ("Sudo", "sudo"))
    side = "shorts"
    cli_example = "btcli lending set-shorting-enabled"

    enabled: bool = field(metadata={"help": "True to let shorts open, false to stop new shorts."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.Lending.set_is_shorting_enabled(enabled=self.enabled))


@register
@dataclass
class SetLongingEnabled(_SetSwitch):
    """Allow or stop the opening of longs (root only).

    Sets the ``IsLongingEnabled`` switch, which is off at launch. The switch
    stops new longs only: open longs still close, pay interest, default, expire
    and settle while it is off. Verify the effect afterwards with the
    ``lending_params`` read (``longing_enabled``).
    """

    op = "set_longing_enabled"
    wraps = (("Lending", "set_is_longing_enabled"), ("Sudo", "sudo"))
    side = "longs"
    cli_example = "btcli lending set-longing-enabled"

    enabled: bool = field(metadata={"help": "True to let longs open, false to stop new longs."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.Lending.set_is_longing_enabled(enabled=self.enabled))


def _range_help(text: str, bounds: tuple[int, int]) -> str:
    low, high = bounds
    return f"{text} From {low:,} to {high:,}. {UNCHANGED_HELP}"


class _SetGroup(Intent):
    """A root setter of one parameter group.

    The chain call replaces the whole group. A field that is not passed keeps
    the value in force, read from the chain when the call is built, so one
    parameter can change without the others being typed again.
    """

    signer = "coldkey"
    origin = "root"
    verify = "lending_params"
    # What the group is called in the summary and in errors.
    group: ClassVar[str]
    # Chain field name -> (lowest, highest) accepted value, in the chain's units.
    bounds: ClassVar[dict[str, tuple[int, int]]]

    def _given(self) -> dict[str, int]:
        """The fields that were passed, by chain field name, in the chain's units."""
        return {
            name: int(getattr(self, name))
            for name in self.bounds
            if getattr(self, name) is not None
        }

    def _require_a_change(self) -> None:
        if not self._given():
            raise BittensorError(
                f"{self.op}: pass at least one parameter to change; the others keep their value"
            )

    async def _in_force(self, substrate) -> dict[str, int]:
        """The group in force on chain, by chain field name."""
        raise NotImplementedError

    def _call(self, values: dict[str, int]):
        """The chain call that replaces the group with ``values``."""
        raise NotImplementedError

    def _text(self, name: str, value: int) -> str:
        return f"{value:,}"

    async def _values(self, substrate) -> tuple[dict[str, int], dict[str, int]]:
        """The group in force and the group this intent sets."""
        live = await self._in_force(substrate)
        new = {**live, **self._given()}
        self._check(new)
        return live, new

    def _check(self, new: dict[str, int]) -> None:
        for name, (low, high) in self.bounds.items():
            if not low <= new[name] <= high:
                raise BittensorError(
                    f"{name} must be from {self._text(name, low)} to "
                    f"{self._text(name, high)}, got {self._text(name, new[name])}"
                )

    async def build(self, substrate, wallet: Any):
        _, new = await self._values(substrate)
        return await substrate.compose(self._call(new))

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        live, new = await self._values(substrate)
        show_facts(
            preview,
            "Parameters",
            [
                (
                    name,
                    f"{self._text(name, live[name])} (not changed)"
                    if live[name] == new[name]
                    else f"{self._text(name, live[name])} → {self._text(name, new[name])}",
                )
                for name in self.bounds
            ],
        )
        preview.preview = {"in_force": live, "new": new}
        return preview

    def summary(self) -> str:
        changes = ", ".join(
            f"{name} to {self._text(name, value)}" for name, value in self._given().items()
        )
        return f"set the {self.group}: {changes}"


@register
@dataclass
class SetShortParams(_SetGroup):
    """Set the parameters of shorts (root only).

    Changes the cover multiple, the open-interest cap and the longest duration
    of shorts. Pass the parameters to change; the others keep the value in
    force. The change is live at once. The cover and the cap are checked only
    when a short opens, so they do not touch open shorts. The duration is read
    at each expiry: a shorter one makes older shorts expire at once.

    Verify the effect afterwards with the ``lending_params`` read (``short``).
    """

    op = "set_short_params"
    wraps = (("Lending", "set_short_params"), ("Sudo", "sudo"))
    group = "short parameters"
    bounds = SHORT_PARAM_BOUNDS
    cli_example = "btcli lending set-short-params"

    cover_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Cover multiple in bps: a short opens only when its collateral and "
                "proceeds reach this multiple of its size (40,000 = 4 times).",
                SHORT_PARAM_BOUNDS["cover_bps"],
            )
        },
    )
    max_short_share_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Open-interest cap in bps: the proceeds of a subnet's shorts may be at "
                "most this share of its pool TAO (100 = 1%).",
                SHORT_PARAM_BOUNDS["max_short_share_bps"],
            )
        },
    )
    max_short_duration_blocks: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Blocks after which a short expires and the chain closes it (50,400 = 7 days).",
                SHORT_PARAM_BOUNDS["max_short_duration_blocks"],
            )
        },
    )

    def __post_init__(self):
        self._require_a_change()

    async def _in_force(self, substrate) -> dict[str, int]:
        params = await lending_runtime_call(substrate, LendingRuntimeApi.params, [])
        return {name: int(params["short"][name]) for name in self.bounds}

    def _call(self, values: dict[str, int]):
        return calls.Lending.set_short_params(params=values)


@register
@dataclass
class SetLongParams(_SetGroup):
    """Set the parameters of longs (root only).

    Changes the scale of the cover, the cap on borrowed TAO and the longest
    duration of longs. Pass the parameters to change; the others keep the value
    in force. The change is live at once. The cover and the cap are checked
    only when a long opens, so they do not touch open longs. The duration is
    read at each expiry: a shorter one makes older longs default at once.

    Verify the effect afterwards with the ``lending_params`` read (``long``).
    """

    op = "set_long_params"
    wraps = (("Lending", "set_long_params"), ("Sudo", "sudo"))
    group = "long parameters"
    bounds = LONG_PARAM_BOUNDS
    cli_example = "btcli lending set-long-params"

    dump_cover_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Scale of a long's cover in bps (10,000 = 1 times). 0 turns the cover check off.",
                LONG_PARAM_BOUNDS["dump_cover_bps"],
            )
        },
    )
    max_long_share_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Cap in bps: the TAO a subnet's longs borrow may be at most this share "
                "of its pool TAO (100 = 1%).",
                LONG_PARAM_BOUNDS["max_long_share_bps"],
            )
        },
    )
    max_long_duration_blocks: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Blocks after which a long expires and defaults (50,400 = 7 days).",
                LONG_PARAM_BOUNDS["max_long_duration_blocks"],
            )
        },
    )

    def __post_init__(self):
        self._require_a_change()

    async def _in_force(self, substrate) -> dict[str, int]:
        params = await lending_runtime_call(substrate, LendingRuntimeApi.long_params, [])
        return {name: int(params["long"][name]) for name in self.bounds}

    def _call(self, values: dict[str, int]):
        return calls.Lending.set_long_params(params=values)


@register
@dataclass
class SetLendingParams(_SetGroup):
    """Set the interest and size parameters of shorts and longs (root only).

    Changes the smallest position, the rates, the delay of a rate rise and the
    interval of interest charges. Pass the parameters to change; the others
    keep the value in force.

    A change that raises ``apr_bps``, ``yield_margin_bps`` or ``rate_cap_bps``,
    or shortens ``rate_delay_blocks``, is not live at once: the whole group
    waits the ``rate_delay_blocks`` in force, so that holders see a higher rate
    before they pay it. Any other change is live at once. A new call replaces a
    group that still waits; the plan warns when one does.

    Verify the effect afterwards with the ``lending_params`` read (``lending``
    and ``pending_lending``).
    """

    op = "set_lending_params"
    wraps = (("Lending", "set_lending_params"), ("Sudo", "sudo"))
    group = "lending parameters"
    bounds = LENDING_PARAM_BOUNDS
    cli_example = "btcli lending set-lending-params"

    min_notional_tao: Optional[Money] = field(
        default=None,
        metadata={
            "help": (
                "Smallest position, in TAO: a short's size at the spot price, a long's "
                f"borrowed TAO. From 0.1 to 10,000. {UNCHANGED_HELP}"
            )
        },
    )
    apr_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Base yearly rate in bps (2,000 = 20%).", LENDING_PARAM_BOUNDS["apr_bps"]
            )
        },
    )
    yield_margin_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Margin in bps: the base rate is at least the stakers' yearly yield plus "
                "this (500 = 5 points).",
                LENDING_PARAM_BOUNDS["yield_margin_bps"],
            )
        },
    )
    rate_cap_bps: Optional[int] = field(
        default=None,
        metadata={
            "help": (
                "Highest yearly rate in bps (20,000 = 200%). From `apr_bps` to "
                f"1,000,000. {UNCHANGED_HELP}"
            )
        },
    )
    rate_delay_blocks: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Blocks a change that raises a rate waits before it is live (21,600 = 3 days).",
                LENDING_PARAM_BOUNDS["rate_delay_blocks"],
            )
        },
    )
    charge_interval_blocks: Optional[int] = field(
        default=None,
        metadata={
            "help": _range_help(
                "Blocks between two interest charges of a position (1,800 = 6 hours).",
                LENDING_PARAM_BOUNDS["charge_interval_blocks"],
            )
        },
    )

    def __post_init__(self):
        if self.min_notional_tao is not None:
            self.min_notional_tao = tao_amount(self.min_notional_tao)
        self._require_a_change()

    def _given(self) -> dict[str, int]:
        given = {
            name: int(getattr(self, name))
            for name in self.bounds
            if name != "min_notional" and getattr(self, name) is not None
        }
        if self.min_notional_tao is not None:
            given["min_notional"] = self.min_notional_tao.rao
        return given

    def _text(self, name: str, value: int) -> str:
        return str(Balance.from_rao(value)) if name == "min_notional" else f"{value:,}"

    def _check(self, new: dict[str, int]) -> None:
        super()._check(new)
        if new["rate_cap_bps"] < new["apr_bps"]:
            raise BittensorError(
                f"rate_cap_bps ({new['rate_cap_bps']:,}) must be at least apr_bps "
                f"({new['apr_bps']:,})"
            )

    async def _state(self, substrate) -> tuple[dict[str, int], Optional[int]]:
        """The group in force, and the block a waiting group is live from (or None)."""
        params = await lending_runtime_call(substrate, LendingRuntimeApi.params, [])
        pending = params["pending_lending"]
        live = {name: int(params["lending"][name]) for name in self.bounds}
        return live, None if pending is None else int(pending[1])

    async def _in_force(self, substrate) -> dict[str, int]:
        return (await self._state(substrate))[0]

    def _call(self, values: dict[str, int]):
        return calls.Lending.set_lending_params(params=values)

    @staticmethod
    def _tightens(live: dict[str, int], new: dict[str, int]) -> bool:
        """Whether the chain makes ``new`` wait: the rule of `LendingParams::tightens`."""
        return (
            new["apr_bps"] > live["apr_bps"]
            or new["yield_margin_bps"] > live["yield_margin_bps"]
            or new["rate_cap_bps"] > live["rate_cap_bps"]
            or new["rate_delay_blocks"] < live["rate_delay_blocks"]
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        live, waits_until = await self._state(substrate)
        new = {**live, **self._given()}
        out = []
        if waits_until is not None:
            out.append(
                f"a parameter group waits to be live from block {waits_until:,}; this "
                "call replaces it. Parameters that are not passed keep the value in "
                "force, not the value that waits"
            )
        if self._tightens(live, new) and live["rate_delay_blocks"] > 0:
            out.append(
                "this change raises a rate or shortens the delay: the whole group is "
                f"live only {live['rate_delay_blocks']:,} blocks after inclusion"
            )
        return out


@register
@dataclass
class SetLendingWorkBudgets(_SetGroup):
    """Set how much lending work the chain does in one block (root only).

    Changes the most interest charges and the most expiries the chain runs in
    one block, for shorts and longs together. Work above a budget waits for the
    next block. Pass the budgets to change; the others keep the value in force.
    The chain stores a budget above its hard maximum (the
    ``MaxChargesPerBlockLimit`` and ``MaxExpiriesPerBlockLimit`` constants) as
    that maximum.

    Verify the effect afterwards with the ``lending_params`` read (``budgets``).
    """

    op = "set_lending_work_budgets"
    wraps = (("Lending", "set_work_budgets"), ("Sudo", "sudo"))
    group = "lending work budgets"
    bounds = WORK_BUDGET_BOUNDS
    cli_example = "btcli lending set-work-budgets"

    max_charges_per_block: Optional[int] = field(
        default=None,
        metadata={"help": f"Most interest charges in one block. At least 1. {UNCHANGED_HELP}"},
    )
    max_expiries_per_block: Optional[int] = field(
        default=None,
        metadata={"help": f"Most expiries in one block. At least 1. {UNCHANGED_HELP}"},
    )

    def __post_init__(self):
        self._require_a_change()

    async def _in_force(self, substrate) -> dict[str, int]:
        params = await lending_runtime_call(substrate, LendingRuntimeApi.params, [])
        return {name: int(params["budgets"][name]) for name in self.bounds}

    def _call(self, values: dict[str, int]):
        return calls.Lending.set_work_budgets(budgets=values)

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out = []
        for name, limit_item in (
            ("max_charges_per_block", constants.Lending.MaxChargesPerBlockLimit),
            ("max_expiries_per_block", constants.Lending.MaxExpiriesPerBlockLimit),
        ):
            value = self._given().get(name)
            limit = await substrate.constant(*limit_item)
            if value is not None and limit is not None and value > int(limit):
                out.append(
                    f"{name} {value:,} is above its hard maximum: the chain stores {int(limit):,}"
                )
        return out
