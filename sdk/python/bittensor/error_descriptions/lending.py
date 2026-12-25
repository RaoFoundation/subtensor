"""Chain error descriptions declared (first) by the `Lending` pallet."""

from __future__ import annotations

from dataclasses import dataclass
from functools import cache
from typing import Optional

from .._generated.errors import ERRORS
from ..error_map import DISPATCH_ERRORS

DESCRIPTIONS: dict[str, str] = {
    "ShortingDisabled": (
        "`open_short` was called while the `Lending.IsShortingEnabled` switch is off. Root "
        "sets it with `set_is_shorting_enabled`. Only new opens stop: an open short still "
        "closes, pays interest, expires and settles. Longs have their own switch. "
        "`btcli lending params` shows both switches. The error also comes in the block in "
        "which root turned on the first switch of the pallet: the chain has no record of "
        "the pool at the start of that block, which the checks of an open read. Retry in "
        "the next block."
    ),
    "BuyLongingDisabled": (
        "`open_buy_long` was called while the `Lending.IsBuyLongingEnabled` switch is off. "
        "Root sets it with `set_is_buy_longing_enabled`. Only new opens stop: an open "
        "buying long still closes, pays interest, expires and settles. Shorts and "
        "borrows have their own switches. `btcli lending params` shows the switches. The "
        "error also comes in the block in which root turned on the first switch of the "
        "pallet: the chain has no record of the pool at the start of that block. Retry "
        "in the next block."
    ),
    "LongingDisabled": (
        "`open_long` was called while the `Lending.IsLongingEnabled` switch is off. Root "
        "sets it with `set_is_longing_enabled`. Only new opens stop: an open long still "
        "closes, pays interest, expires and settles. Shorts and buying longs have their "
        "own switches. `btcli lending params` shows the switches. The error also comes in "
        "the block in which root turned on the first switch of the pallet: the chain has "
        "no record of the pool at the start of that block. Retry in the next block."
    ),
    "DissolutionInProgress": (
        "The subnet is being dissolved (`SubtensorModule.SubnetState` is `PendingDissolution` "
        "or `Dissolving`). From that flag on, the dissolution alone settles the subnet's "
        "shorts and longs, so none opens or closes. Wait for the `ShortSettledOnDissolution` "
        "or `LongSettledOnDissolution` event of the position."
    ),
    "SubnetNotInEmission": (
        "An `open_short`, `open_long` or `open_buy_long` targets root, or a short targets "
        "a subnet before `start_call`: root has no lending pool, and a short needs the "
        "first-emission block. Check `FirstEmissionBlockNumber` and choose a started dynamic "
        "subnet with `btcli lending market --netuid N`. Stable one-for-one pools use "
        "`StableSubnetNotAllowed`; subtoken and registration flags do not gate an open."
    ),
    "StableSubnetNotAllowed": (
        "`open_short`, `open_long` or `open_buy_long` targets a stable one-for-one subnet "
        "(`SubtensorModule.SubnetMechanism` is zero). No lending position can open on such "
        "a pool, and its open quote fails with the same error. Choose a dynamic-mechanism "
        "subnet with `btcli lending market --netuid N`."
    ),
    "PositionExists": (
        "The caller already has a position of this side on this subnet. A coldkey holds at "
        "most one short, one long and one buying long per subnet. Read `Lending.Positions` "
        "(shorts), `Lending.LongPositions` (longs) or `Lending.BuyLongPositions` (buying "
        "longs) for the subnet and the coldkey, or list them with "
        "`btcli lending positions`. Close the position before opening another one of the "
        "same side."
    ),
    "TooManyPositions": (
        "The caller already holds the most positions one coldkey may hold, shorts and longs "
        "together: the `Lending.MaxPositionsPerHolder` constant. Read "
        "`Lending.HolderPositions` for the coldkey, or list its positions with "
        "`btcli lending positions`, and close a position first."
    ),
    "NoPosition": (
        "`close_short`, `close_long`, `close_buy_long` or a close quote names a subnet on "
        "which the caller has no open position of that side. Read `Lending.Positions` "
        "(shorts), `Lending.LongPositions` (longs) or `Lending.BuyLongPositions` (buying "
        "longs) for the subnet and the coldkey, or list them with "
        "`btcli lending positions`. A position that expired, defaulted or was settled at a "
        "dissolution is already removed."
    ),
    "InvalidAmount": (
        "An amount is zero or too large for the pool: the alpha `q` of `open_short` is zero, "
        "the `lifted_tao` of `open_long` or `open_buy_long` is zero, or the lift would take "
        "all of the pool's "
        "TAO or alpha. Pass a value above zero, in rao, and below the pool's reserves."
    ),
    "AlphaSupplyCap": (
        "The mint of `open_short` would take the subnet's alpha issuance past 21,000,000 "
        "alpha. Compare `q` with the room left under the cap (`SubnetAlphaIn` plus "
        "`SubnetAlphaOut` plus the protocol alpha) and open a smaller short."
    ),
    "SlippageExceeded": (
        "The trade is worse than the caller's bound. For `open_short`, the sale of the minted "
        "alpha pays less than `min_tao_out`. For `close_short`, the buy-back of the alpha "
        "costs more than `max_tao_in`, or the pool cannot sell that much alpha at any price. "
        "Call the `quote_open_short` or `quote_close_short` runtime API for the current "
        "amounts and set the bound from them. `btcli lending short open` and `short close` "
        "set it from the quote and `--rate-tolerance`; retry, or pass a larger tolerance. "
        "For `open_buy_long`, the buy returns less alpha than `min_alpha_out`; the "
        "`quote_open_buy_long` runtime API gives the alpha the buy returns now. In the rails "
        "and the tUSD/TAO pool, the result is worse than the minimum the caller set: fewer "
        "shares, less of an asset, or less of an order's destination. Quote again and "
        "resubmit, or raise the tolerance."
    ),
    "BelowMinNotional": (
        "The position is too small. For a short, `q` times the pool's spot price at the "
        "start of the block is below `min_notional` of `Lending.LendingParamsStore`; a buy "
        "earlier in the same block does not raise that price. The `quote_open_short` "
        "runtime API gives the size as `notional`, on the pool as it is when the quote "
        "runs. For a long, `lifted_tao` is below `min_notional`. Open a larger position."
    ),
    "ShortInterestCapExceeded": (
        "The open would take the proceeds of the subnet's open shorts "
        "(`Lending.ShortProceedsTotal`) past `max_short_share_bps` of the pool's TAO at the "
        "start of the block, less the proceeds of this short. A buy earlier in the same "
        "block does not add room. The `market` runtime API gives the room left as "
        "`cap_room`, and `btcli lending market --netuid N` shows it. Open a smaller short "
        "or wait for other shorts to end."
    ),
    "LongInterestCapExceeded": (
        "The open would take the lifted TAO of the subnet's open longs and buying longs "
        "(`Lending.LongLiftTotal`) past `max_long_share_bps` of the pool's TAO after the "
        "lift. The open must be within the cap on the pool as it was at the start of the "
        "block and on the pool as it is now, so a buy earlier in the same block adds no "
        "room. The `market` runtime API gives the room left on the pool now as "
        "`long_cap_room`, and `btcli lending market --netuid N` shows it. Lift less TAO or "
        "wait for other longs to end."
    ),
    "CoverageNotMet": (
        "The cover of the open is not met. For a short, the collateral plus the sale "
        "proceeds are below `cover_bps` (4 times by default) of the larger of the proceeds "
        "and `q` times the pool's spot price at the start of the block; the "
        "`quote_open_short` runtime API gives `min_collateral` for a given `q`. For a long, "
        "the cover counts alpha: `collateral_alpha` plus the alpha the lift takes out of "
        "the pool is below the dump cover of `lifted_tao`. The dump cover is the alpha that "
        "makes the pool whole if the lifted TAO never comes back and all the subnet's "
        "alpha is sold into the pool, plus the alpha that pays the most interest the long "
        "can owe; `dump_cover_bps` scales it. The open must meet the cover on the pool as "
        "it was at the start of the block and on the pool as it is now. A buying long "
        "needs the same cover; the alpha its buy adds does not count. The "
        "`quote_open_long` and `quote_open_buy_long` runtime APIs give the "
        "two sides as `lifted_alpha` and `required_alpha`: the open needs "
        "`collateral_alpha + lifted_alpha >= required_alpha`. The cover moves with the pool "
        "between the quote and the block of the open. `btcli lending short open`, "
        "`borrow open` and `long open` therefore lock a cushion on top of what the quote "
        "needs: enough for a move of up to `--rate-tolerance` (5% unless set). A larger "
        "move still rejects the open. Retry, pass a larger `--rate-tolerance`, or set "
        "your own amount with `--collateral`. A call that passes the bare minimum of "
        "the quote as its collateral fails on any move against it."
    ),
    "InsufficientStake": (
        "`open_long` or `open_buy_long` names a hotkey on which the caller has less free "
        "alpha stake on this "
        "subnet than `collateral_alpha`. Stake that a conviction lock or a miner collateral "
        "holds does not count. Check the coldkey's stake on the hotkey and the subnet, e.g. "
        "via `btcli stake list`, and name less alpha or stake more first."
    ),
    "CloseInsolvent": (
        "The short cannot pay for its close: its proceeds and collateral cannot pay for the "
        "buy-back of its alpha at the current pool price. A close is paid from the locked TAO "
        "only, never from the free balance, and it is all or nothing, so the short stays open "
        "until the price falls enough or its collateral runs out. The buy-back price "
        "includes a safety margin on the rounded-up pool cost. Once the chain has tried to "
        "close it, at a random block of the day after its longest duration, it pays "
        "the highest rate, and the chain tries the full close again at each interest charge, "
        "until the close can be paid or the short defaults. Collateral is fixed at the open "
        "and cannot be added. A buying long fails with this error at its close when all "
        "its locked alpha would sell for less than the TAO it borrowed, or when the pool "
        "takes only a part of that sale: the buying long stays open until the price rises "
        "enough or it defaults. A borrow (`close_long`) never fails with this error."
    ),
    "BuyBackUnderfilled": (
        "The short's buy-back paid the rounded-up pool cost plus its safety margin, and "
        "the swap still returned less alpha than the short owes. The close is refused and "
        "nothing is kept: the position, the locked TAO and the pool are unchanged. Retry "
        "the close. Alpha above the amount owed is not returned to the holder; it stays "
        "in the pool."
    ),
    "InvalidParams": (
        "A root parameter call (`set_short_params`, `set_long_params`, "
        "`set_lending_params`, `set_short_yield_per_root_proportion` or "
        "`set_long_yield_per_root_proportion`) carries a value outside its bounds or a "
        "rate cap below `apr_bps`. Nothing was written. Check each field against "
        "the bounds in `docs/lending/SPEC-v2.3.md`, section 12, and "
        "`docs/lending/SPEC-longs.md`, section 14."
    ),
}


# ── Plain-language guides ────────────────────────────────────────────────────
#
# `DESCRIPTIONS` above is the technical reference: it names storage items,
# extrinsic arguments and runtime APIs, and feeds `btcli explain` and the docs
# pages. The guides below are what a failed `btcli lending` command prints
# first: a stable code, what happened, why, and what to do next, in plain words.
#
# A code is `LEND-E` and the error's index in the `Lending` pallet's metadata,
# three digits wide: `LEND-E003` is `Lending.PositionExists`, module error 35/3.
# The chain cannot reorder its error variants without breaking the encoding,
# so the codes stay stable. A test checks every code against the generated
# error table, and that every variant of the pallet has a guide.
#
# `next` may name two placeholders that the CLI fills in from the failed
# command: `{netuid}` (the subnet) and `{group}` (the command group: `short`,
# `borrow` or `long`). Without that context they read `N` and
# `short|borrow|long`.

LENDING_CODE_PREFIX = "LEND-E"

# The `btcli lending` command group of each user-facing lending call, which a
# guide's `{group}` placeholder names. `borrow` is the walk-away long
# (`open_long`); `long` is the buying long (`open_buy_long`).
LENDING_OP_GROUPS: dict[str, str] = {
    "open_short": "short",
    "close_short": "short",
    "open_long": "borrow",
    "close_long": "borrow",
    "open_buy_long": "long",
    "close_buy_long": "long",
}


@dataclass(frozen=True)
class LendingErrorGuide:
    """A plain-language explanation of one `Lending` pallet error."""

    code: str
    name: str
    what: str
    why: str
    next: str

    def next_step(self, *, netuid: Optional[int] = None, group: Optional[str] = None) -> str:
        """`next` with the failed command's subnet and command group filled in."""
        return self.next.format(
            netuid="N" if netuid is None else netuid,
            group=group or "short|borrow|long",
        )

    def to_dict(self, *, netuid: Optional[int] = None, group: Optional[str] = None) -> dict:
        return {
            "code": self.code,
            "name": self.name,
            "what": self.what,
            "why": self.why,
            "next": self.next_step(netuid=netuid, group=group),
        }


def _guide(index: int, name: str, what: str, why: str, next: str) -> LendingErrorGuide:
    return LendingErrorGuide(f"{LENDING_CODE_PREFIX}{index:03d}", name, what, why, next)


_SWITCHED_OFF_RETRY = (
    "Check the switches with `btcli lending params` and try again once they are on. "
    "If they were switched on a moment ago, retry in the next block."
)

GUIDES: dict[str, LendingErrorGuide] = {
    guide.name: guide
    for guide in (
        _guide(
            0,
            "ShortingDisabled",
            "Opening new shorts is switched off on this network.",
            "The network's administrators have turned off new shorts. Shorts that are "
            "already open are not affected: they can still be closed. New shorts are also "
            "refused in the one block in which lending was first switched on.",
            _SWITCHED_OFF_RETRY,
        ),
        _guide(
            1,
            "DissolutionInProgress",
            "This subnet is being shut down, so no position on it can be opened or closed.",
            "When a subnet is shut down, the chain settles every position on it by "
            "itself and pays out what each one is owed. There is nothing for you to do.",
            "Follow your positions with `btcli lending positions`; a position leaves the "
            "list once the shutdown has settled it. Open new positions on another subnet.",
        ),
        _guide(
            2,
            "SubnetNotInEmission",
            "Positions cannot be opened on this subnet right now.",
            "Root has no lending pool, and a short cannot open before its subnet has "
            "started. A stable one-for-one subnet has a separate error.",
            "Check the subnet with `btcli lending market --netuid {netuid}`, or pick a "
            "started dynamic subnet from `btcli subnets list`.",
        ),
        _guide(
            3,
            "PositionExists",
            "You already have this kind of position on this subnet.",
            "A wallet can hold at most one short, one borrow and one long on each subnet.",
            "See it with `btcli lending show --netuid {netuid}`. To open a new one, close "
            "it first with `btcli lending {group} close --netuid {netuid}`.",
        ),
        _guide(
            4,
            "TooManyPositions",
            "Your wallet already holds the most lending positions allowed.",
            "The chain limits how many shorts, borrows and longs one wallet can hold in "
            "total, across all subnets.",
            "List them with `btcli lending positions` and close one with "
            "`btcli lending short|borrow|long close --netuid N` before opening another.",
        ),
        _guide(
            5,
            "NoPosition",
            "You have no open position of this kind on this subnet.",
            "There is nothing to close or quote. The position was never opened, was "
            "already closed, or the chain ended it: it ran out of collateral, reached "
            "its longest duration, or its subnet was shut down.",
            "List what you hold with `btcli lending positions`, or look at this subnet "
            "with `btcli lending show --netuid {netuid}`.",
        ),
        _guide(
            6,
            "InvalidAmount",
            "The amount is zero, or too large for this subnet's pool.",
            "An amount must be above zero, and a position cannot take all of the TAO or "
            "all of the alpha in the subnet's pool.",
            "Use a smaller amount above zero. See the size of the pool with "
            "`btcli lending market --netuid {netuid}`.",
        ),
        _guide(
            7,
            "AlphaSupplyCap",
            "This short would take the subnet's alpha supply past its limit of 21,000,000.",
            "Opening a short creates new alpha, and a subnet can never have more than "
            "21,000,000 alpha.",
            "Open a smaller short with a lower `--alpha`, e.g. "
            "`btcli lending short open --netuid {netuid} --alpha 1`.",
        ),
        _guide(
            8,
            "SlippageExceeded",
            "The price moved too far before your transaction ran, so it was refused to "
            "protect you.",
            "The trade would have paid you less, or cost you more, than the limit that "
            "`--rate-tolerance` sets (5% unless you set it). Nothing changed.",
            "Check the price with `btcli lending market --netuid {netuid}`, then run the "
            "same command again for a fresh quote, or add `--rate-tolerance 0.1` to it to "
            "accept a move of up to 10%.",
        ),
        _guide(
            9,
            "BelowMinNotional",
            "This position is smaller than the smallest size allowed.",
            "Every position must be worth at least a minimum amount of TAO.",
            "See the smallest size with `btcli lending market --netuid {netuid}` and use "
            "a larger amount.",
        ),
        _guide(
            10,
            "ShortInterestCapExceeded",
            "There is not enough room left for new shorts on this subnet.",
            "The chain caps the total size of all shorts on a subnet compared with the "
            "size of its pool, and this short would go past that cap.",
            "See the room left with `btcli lending market --netuid {netuid}`. Open a "
            "smaller short, or wait for other shorts to close.",
        ),
        _guide(
            11,
            "CoverageNotMet",
            "The collateral is not enough to back this position.",
            "Every position must lock enough collateral to survive a large price move. "
            "The price moved after the quote, and the collateral is now short of what "
            "the chain asks for.",
            "Check the price with `btcli lending market --netuid {netuid}`, then run the "
            "same command again for a fresh quote, add `--rate-tolerance 0.1` for a larger "
            "safety cushion, or lock more with `--collateral`.",
        ),
        _guide(
            12,
            "InsufficientBalance",
            "Your wallet does not have enough free TAO for this.",
            "Opening a short locks TAO collateral from your free balance, and closing a "
            "borrow pays the borrowed TAO back from it. The wallet must also keep a small "
            "minimum balance.",
            "Check your balance with `btcli wallet balance`, then add TAO or use a smaller amount.",
        ),
        _guide(
            13,
            "CloseInsolvent",
            "This position cannot be closed now: what it has locked would not pay for the close.",
            "For a short, the locked TAO cannot buy back all the alpha it owes at the "
            "current price. For a long, selling its locked alpha would not repay the "
            "borrowed TAO. A close never takes from your free balance, so the position "
            "stays open.",
            "See what a close would do with `btcli lending show --netuid {netuid}` and "
            "try again when the price has moved your way. The chain ends the position by "
            "itself after its longest duration.",
        ),
        _guide(
            14,
            "InvalidParams",
            "A lending setting is outside its allowed range; nothing was changed.",
            "Only the chain's administrators can change lending settings, and every "
            "setting has limits.",
            "Compare the values with the ones in force (`btcli lending params`) and with "
            "the limits in the lending documentation.",
        ),
        _guide(
            15,
            "Overflow",
            "An amount was too large to compute, so nothing changed.",
            "A number in this operation went past what the chain can hold.",
            "Use a smaller amount; see the size of the pool with "
            "`btcli lending market --netuid {netuid}`. If this happens with an ordinary "
            "amount, report it.",
        ),
        _guide(
            16,
            "LongingDisabled",
            "Opening new borrows is switched off on this network.",
            "The network's administrators have turned off new borrows. Borrows that are "
            "already open are not affected: they can still be closed. New borrows are also "
            "refused in the one block in which lending was first switched on.",
            _SWITCHED_OFF_RETRY,
        ),
        _guide(
            17,
            "LongInterestCapExceeded",
            "There is not enough room left to borrow on this subnet.",
            "The chain caps the total TAO that borrows and longs take from a subnet's "
            "pool, and this one would go past that cap.",
            "See the room left with `btcli lending market --netuid {netuid}`. Borrow "
            "less (a lower `--tao` or `--alpha`), or wait for other positions to close.",
        ),
        _guide(
            18,
            "InsufficientStake",
            "You do not have enough free stake on this hotkey on this subnet.",
            "Borrows and longs lock alpha from your stake on the hotkey you name. Stake "
            "that is already locked for something else does not count.",
            "Check your stake with `btcli stake list`. Use less alpha, name another "
            "`--hotkey`, or add stake first with `btcli stake add`.",
        ),
        _guide(
            19,
            "BuyLongingDisabled",
            "Opening new longs is switched off on this network.",
            "The network's administrators have turned off new longs. Longs that are "
            "already open are not affected: they can still be closed. New longs are also "
            "refused in the one block in which lending was first switched on.",
            _SWITCHED_OFF_RETRY,
        ),
        _guide(
            20,
            "BuyBackUnderfilled",
            "The buy-back came out slightly short, so the close was refused. Nothing changed.",
            "Closing a short buys back the alpha it owes. The pool returned a little less "
            "alpha than that, so the chain kept the short as it was.",
            "Run `btcli lending short close --netuid {netuid}` again.",
        ),
        _guide(
            21,
            "StableSubnetNotAllowed",
            "Lending positions cannot be opened on this stable subnet.",
            "Shorts, borrows and longs require a dynamic-mechanism subnet. This subnet "
            "uses a stable one-for-one pool.",
            "Check another subnet with `btcli lending market --netuid N`, or choose one "
            "from `btcli subnets list`.",
        ),
    )
}

GUIDES_BY_CODE: dict[str, LendingErrorGuide] = {guide.code: guide for guide in GUIDES.values()}


@cache
def _lending_only_names() -> frozenset[str]:
    """Names that only the `Lending` pallet declares, so the bare name is enough."""
    pallets: dict[str, set[str]] = {}
    for info in ERRORS.values():
        pallets.setdefault(info.name, set()).add(info.pallet)
    return frozenset(
        name
        for name, owners in pallets.items()
        if owners == {"Lending"} and name not in DISPATCH_ERRORS
    )


def lending_guide(
    name: Optional[str], *, pallet: Optional[str] = None, lending_call: bool = False
) -> Optional[LendingErrorGuide]:
    """The guide of a chain error, when it is a `Lending` pallet error.

    A name only the `Lending` pallet declares is enough. A name other pallets
    declare too (`InsufficientBalance`, `Overflow`) needs `pallet="Lending"`, or
    `lending_call=True` when the error is known to come from a lending call
    whose pallet the receipt did not name.
    """
    guide = GUIDES.get(name or "")
    if guide is None:
        return None
    if pallet is not None:
        return guide if pallet == "Lending" else None
    return guide if lending_call or name in _lending_only_names() else None
