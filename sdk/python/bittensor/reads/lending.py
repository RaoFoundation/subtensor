"""Lending reads: the switches and parameters, a subnet's market, positions, and quotes.

A short borrows alpha: the chain mints it, sells it into the subnet pool and locks
the TAO of the sale with the holder's TAO collateral. A borrow (the chain's `long`)
borrows TAO: the holder locks alpha from their stake and the chain pays TAO out of
the pool. A buying long (the chain's `buy_long`) locks alpha too, and the chain
spends the borrowed TAO on more alpha, which it locks with it. Every read here is
one call of the chain's `LendingRuntimeApi`, with amounts decoded into balances.
"""

from __future__ import annotations

import asyncio
from typing import Any, Optional

from .._generated import runtime_apis as api
from .._generated import storage as st
from .._transport.errors import RuntimeApiNotFound, StorageFunctionNotFound
from ..balance import Balance
from ..hyperparams import FIXED128_ONE, U64_MAX
from ..result import BittensorError, chain_error_from_dispatch
from .base import read

CATEGORY = "Lending"

NO_LENDING = "this network's runtime has no lending pallet; shorts and longs are not available here"


async def lending_runtime(view, method, params: list) -> Any:
    """One `LendingRuntimeApi` call on a view; a runtime without the pallet says so."""
    try:
        return await view.runtime(method, params)
    except RuntimeApiNotFound:
        raise BittensorError(NO_LENDING) from None


def quote_or_raise(quote: Any) -> dict:
    """The `Ok` side of a quote, or the chain error that stops the operation."""
    if "Err" in quote:
        raise chain_error_from_dispatch(quote["Err"])
    return quote["Ok"]


def _ints(group: dict) -> dict:
    return {name: int(value) for name, value in group.items()}


def _lending_group(view, group: dict) -> dict:
    """The interest and size parameters, with the minimum size as a TAO balance."""
    values = _ints(group)
    return {"min_notional_tao": view.balance(values.pop("min_notional"), 0), **values}


def _spot_price(value: Any) -> float:
    """A `U64F64` price (`{'bits': ...}` or a raw integer) as TAO per alpha."""
    bits = value.get("bits") if isinstance(value, dict) else value
    return int(bits or 0) / FIXED128_ONE


def _short_kind(value: Any) -> str:
    """The funding of a short (`Lift` or `Mint`) in lower case. A runtime from before
    lift-funded shorts reports none: its shorts are all minted."""
    if isinstance(value, dict):
        value = next(iter(value), None)
    return str(value or "Mint").lower()


async def _short_funding(view) -> str:
    """The funding of new shorts, `lift` or `mint`. The switch defaults to `lift`; a
    runtime from before lift-funded shorts has no switch and mints every short."""
    try:
        value = await view.query(st.Lending.ShortFunding, [])
    except StorageFunctionNotFound:
        return "mint"
    return _short_kind(value or "Lift")


async def _yield_multiplier(view, item, default: int = 2) -> int:
    """A side's yield-per-root-proportion multiplier; defaults to 2 when missing."""
    try:
        value = await view.query(item, [])
    except StorageFunctionNotFound:
        return default
    return int(value if value is not None else default)


def _short_record(view, coldkey: str, info: dict) -> dict:
    position = info["position"]
    netuid = int(info["netuid"])
    return {
        "netuid": netuid,
        "coldkey": coldkey,
        "kind": _short_kind(position.get("kind")),
        "amount_alpha": view.balance(int(position["q"]), netuid),
        "proceeds_tao": view.balance(int(position["proceeds"]), 0),
        "lifted_tao": view.balance(int(position.get("lifted_tao") or 0), 0),
        "collateral_tao": view.balance(int(position["collateral"]), 0),
        "debt_value_tao": view.balance(int(info["notional"]), 0),
        "rate_bps": int(info["rate_bps"]),
        "opened_at": int(position["opened_at"]),
        "charge_by": int(position["charge_by"]),
        "ends_from": int(info["ends_from"]),
        "ends_by": int(info["ends_by"]),
        "custody": str(info["custody"]),
    }


def _long_record(view, coldkey: str, info: dict) -> dict:
    position = info["position"]
    netuid = int(info["netuid"])
    return {
        "netuid": netuid,
        "coldkey": coldkey,
        "hotkey": str(position["hotkey"]),
        "amount_tao": view.balance(int(position["lifted_tao"]), 0),
        "lifted_alpha": view.balance(int(position["lifted_alpha"]), netuid),
        "collateral_alpha": view.balance(int(position["collateral"]), netuid),
        "collateral_value_tao": view.balance(int(info["sale_value"]), 0),
        "rate_bps": int(info["rate_bps"]),
        "opened_at": int(position["opened_at"]),
        "charge_by": int(position["charge_by"]),
        "ends_from": int(info["ends_from"]),
        "ends_by": int(info["ends_by"]),
    }


@read("lending_params", {}, category=CATEGORY)
async def lending_params(view) -> dict:
    """Whether shorts and longs may open, and every lending parameter in force.

    `shorting_enabled`, `longing_enabled` (borrows) and `buy_longing_enabled`
    (buying longs) are the three root switches. A switch stops new opens only:
    open positions still close, pay interest and expire. `short_funding` is how
    new shorts are funded: `lift` (out of the pool, the default) or `mint`. Open
    shorts keep the kind they opened with.

    The parameter groups, with rates and shares in basis points (bps; 10,000 bps
    are 100%) and durations in blocks:

    - `short`: `cover_bps` (the collateral and the proceeds of a short must reach
      this multiple of its size), `max_short_share_bps` (the proceeds of a
      subnet's shorts may be at most this share of its pool TAO) and
      `max_short_duration_blocks` (a short expires after it).
    - `long`: `dump_cover_bps` (the scale of a long's cover; 0 turns the cover
      check off), `max_long_share_bps` (the TAO a subnet's longs borrow may be at
      most this share of its pool TAO), `max_long_duration_blocks`, `apr_bps`
      (the base yearly rate) and `rate_cap_bps` (no long rate is above it).
      Borrows and buying longs share this group.
    - `lending`: `min_notional_tao` (the smallest position) and
      `charge_interval_blocks` (the blocks between two interest charges) are
      shared. `apr_bps` and `rate_cap_bps` are the independent short settings.
      `yield_margin_bps` is retained for compatibility but ignored by both sides.
      Each side's base is its APR or that side's staker yield
      (`X × root_proportion`), whichever is higher, capped by that side's cap.
      `short_yield_per_root_proportion` and `long_yield_per_root_proportion` are
      the sudo-settable multipliers `X_short` and `X_long` (default 2).
      A change of a parameter is live at once.
    """
    view = await view.at()
    params, long_params, short_funding, short_yield, long_yield = await asyncio.gather(
        lending_runtime(view, api.LendingRuntimeApi.params, []),
        lending_runtime(view, api.LendingRuntimeApi.long_params, []),
        _short_funding(view),
        _yield_multiplier(view, st.Lending.ShortYieldPerRootProportion),
        _yield_multiplier(view, st.Lending.LongYieldPerRootProportion),
    )
    return {
        "shorting_enabled": bool(params["is_shorting_enabled"]),
        "short_funding": short_funding,
        "short_yield_per_root_proportion": short_yield,
        "longing_enabled": bool(long_params["is_longing_enabled"]),
        "buy_longing_enabled": bool(long_params["is_buy_longing_enabled"]),
        "long_yield_per_root_proportion": long_yield,
        "short": _ints(params["short"]),
        "long": _ints(long_params["long"]),
        "lending": _lending_group(view, params["lending"]),
    }


@read(
    "lending_market",
    {"netuid": "integer"},
    category=CATEGORY,
    param_docs={"netuid": "Subnet to query."},
)
async def lending_market(view, netuid: int) -> Optional[dict]:
    """A subnet's lending market: its pool, what is borrowed, the room left, and the rates.

    None when the subnet does not exist. Positions open only on non-root,
    dynamic-mechanism subnets that are not dissolving. `in_emission_set` reports
    whether the chain emits to the subnet; it is not an admission requirement.

    - `pool_tao`, `pool_alpha` and `spot_price` (TAO per alpha): the subnet pool now.
    - `staker_yield_bps`: the short-side yearly yield as lending reads it, in bps:
      `X_short × root_proportion` (default `X_short = 2`).
    - `long_staker_yield_bps`: the long-side yearly yield, in bps:
      `X_long × root_proportion` (default `X_long = 2`).
    - Shorts: `short_base_rate_bps` (the yearly util-scaled short rate before
      per-position stretch: floor base scaled linearly by open-interest
      utilisation of the short cap up to `rate_cap_bps`), `short_alpha_owed`
      (the alpha the open shorts owe), `short_proceeds_tao` (the TAO their sales
      paid), `short_room_tao` (the most proceeds one more short can add under the
      cap) and `residual_alpha` (minted alpha that defaulted shorts did not buy
      back).
    - Longs: `long_base_rate_bps`, `long_borrowed_tao` (the TAO the open longs
      borrowed) and `long_room_tao` (the most TAO one more long can borrow under
      the cap).
    """
    # Prefer `market_v2` (LendingRuntimeApi api_version 2): full MarketView with
    # `long_staker_yield_bps`. Older nodes only expose `market` (v1 MarketViewV1
    # without that field); fall back and mirror the short-side yield.
    try:
        market = await view.runtime(api.LendingRuntimeApi.market_v2, [netuid])
    except RuntimeApiNotFound:
        market = await lending_runtime(view, api.LendingRuntimeApi.market, [netuid])
    if market is None:
        return None
    short_yield = int(market["staker_yield_bps"])
    long_yield = int(market.get("long_staker_yield_bps", short_yield))
    return {
        "netuid": netuid,
        "in_emission_set": bool(market["in_emission_set"]),
        "is_dissolving": bool(market["is_dissolving"]),
        "pool_tao": view.balance(int(market["pool_tao"]), 0),
        "pool_alpha": view.balance(int(market["pool_alpha"]), netuid),
        "spot_price": _spot_price(market["spot_price"]),
        "staker_yield_bps": short_yield,
        "long_staker_yield_bps": long_yield,
        "short_base_rate_bps": int(market["base_rate_bps"]),
        "short_alpha_owed": view.balance(int(market["synthetic_outstanding"]), netuid),
        "short_proceeds_tao": view.balance(int(market["short_proceeds_total"]), 0),
        "short_room_tao": view.balance(int(market["cap_room"]), 0),
        "residual_alpha": view.balance(int(market["residual_alpha"]), netuid),
        "long_base_rate_bps": int(market["long_base_rate_bps"]),
        "long_borrowed_tao": view.balance(int(market["long_lift_total"]), 0),
        "long_room_tao": view.balance(int(market["long_cap_room"]), 0),
    }


@read(
    "short_position",
    {"netuid": "integer", "coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"netuid": "Subnet of the short.", "coldkey_ss58": "Coldkey holding the short."},
)
async def short_position(view, netuid: int, coldkey_ss58: str) -> Optional[dict]:
    """The short a coldkey holds on a subnet, or None.

    A coldkey holds at most one short on a subnet. `kind` is `lift` (the alpha it
    sold was lifted out of the pool with `lifted_tao` of TAO, which custody holds
    for the pool and every end returns) or `mint` (the alpha was minted).
    `amount_alpha` is the alpha the short owes. `proceeds_tao` (the TAO its sale
    paid) and `collateral_tao` are locked in the `custody` account; interest is
    taken from the collateral, so it falls. The interest is burned as TAO; it does
    not touch the pool and does not lower `amount_alpha`. `debt_value_tao` is the
    alpha owed at the spot price now. `rate_bps` is its yearly rate now, in bps.
    `opened_at`, `charge_by`, `ends_from` and `ends_by` are block numbers. The next
    interest charge is at a random block, at the latest `charge_by`; no one knows
    the block ahead of time. The chain does not end the short before `ends_from`.
    From that block to `ends_by`, at a random block, the chain closes the short in
    full with no price bound, if the locked TAO can pay for the whole buy-back. If
    it cannot, the short is force-settled in that same block as a default: interest
    is charged, the locked TAO buys back what it can, the rest of the alpha is
    written off, and the position is removed.
    """
    info = await lending_runtime(view, api.LendingRuntimeApi.position, [coldkey_ss58, netuid])
    return _short_record(view, coldkey_ss58, info) if info else None


@read(
    "short_positions",
    {"coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"coldkey_ss58": "Coldkey holding the shorts."},
)
async def short_positions(view, coldkey_ss58: str) -> list[dict]:
    """Every short a coldkey holds, on every subnet. Each is as `short_position` gives it."""
    infos = await lending_runtime(view, api.LendingRuntimeApi.positions_of, [coldkey_ss58])
    return [_short_record(view, coldkey_ss58, info) for info in infos or []]


@read(
    "long_position",
    {"netuid": "integer", "coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"netuid": "Subnet of the long.", "coldkey_ss58": "Coldkey holding the long."},
)
async def long_position(view, netuid: int, coldkey_ss58: str) -> Optional[dict]:
    """The long a coldkey holds on a subnet, or None.

    A coldkey holds at most one long on a subnet. `amount_tao` is the TAO the long
    borrowed; the close repays it. `collateral_alpha` is the alpha locked from the
    stake on `hotkey`; interest is paid by sales of it, so it falls, and the close
    returns the rest to that stake. `collateral_value_tao` is what the pool would
    pay for the collateral now. `lifted_alpha` is the alpha taken out of the pool
    with the TAO, which the close puts back. `rate_bps` is its yearly rate now, in
    bps. `opened_at`, `charge_by`, `ends_from` and `ends_by` are block numbers.
    The next interest charge is at a random block, at the latest `charge_by`. A
    long that is not closed before `ends_from` defaults at a random block from
    there to `ends_by`.
    """
    info = await lending_runtime(view, api.LendingRuntimeApi.long_position, [coldkey_ss58, netuid])
    return _long_record(view, coldkey_ss58, info) if info else None


@read(
    "long_positions",
    {"coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"coldkey_ss58": "Coldkey holding the longs."},
)
async def long_positions(view, coldkey_ss58: str) -> list[dict]:
    """Every long a coldkey holds, on every subnet. Each is as `long_position` gives it."""
    infos = await lending_runtime(view, api.LendingRuntimeApi.longs_of, [coldkey_ss58])
    return [_long_record(view, coldkey_ss58, info) for info in infos or []]


@read(
    "buy_long_position",
    {"netuid": "integer", "coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={
        "netuid": "Subnet of the buying long.",
        "coldkey_ss58": "Coldkey holding the buying long.",
    },
)
async def buy_long_position(view, netuid: int, coldkey_ss58: str) -> Optional[dict]:
    """The buying long a coldkey holds on a subnet, or None.

    A coldkey holds at most one buying long on a subnet. `amount_tao` is the TAO
    the pool lent and the open spent on alpha; the close puts it back by a sale
    of locked alpha. `collateral_alpha` is the alpha locked: the alpha taken
    from the stake on `hotkey` and the alpha the open bought, less the alpha
    sold for interest. `collateral_value_tao` is what the pool would pay for it
    now. `lifted_alpha` is the alpha taken out of the pool with the TAO, which
    the close puts back. `rate_bps` is its yearly rate now, in bps. `opened_at`,
    `charge_by`, `ends_from` and `ends_by` are block numbers. The next interest
    charge is at a random block, at the latest `charge_by`. A buying long that
    is not closed before `ends_from` defaults at a random block from there to
    `ends_by`.
    """
    info = await lending_runtime(
        view, api.LendingRuntimeApi.buy_long_position, [coldkey_ss58, netuid]
    )
    return _long_record(view, coldkey_ss58, info) if info else None


@read(
    "buy_long_positions",
    {"coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"coldkey_ss58": "Coldkey holding the buying longs."},
)
async def buy_long_positions(view, coldkey_ss58: str) -> list[dict]:
    """Every buying long a coldkey holds. Each is as `buy_long_position` gives it."""
    infos = await lending_runtime(view, api.LendingRuntimeApi.buy_longs_of, [coldkey_ss58])
    return [_long_record(view, coldkey_ss58, info) for info in infos or []]


@read(
    "quote_open_short",
    {"netuid": "integer", "amount_alpha": "number"},
    category=CATEGORY,
    param_docs={"netuid": "Subnet to short.", "amount_alpha": "Alpha the short borrows and sells."},
)
async def quote_open_short(view, netuid: int, amount_alpha: float) -> dict:
    """What a short of `amount_alpha` would do now, and the collateral it needs.

    `proceeds_tao` is the TAO the sale of the alpha would pay. `debt_value_tao` is
    the alpha at the spot price before the sale. `cover_tao` is what the
    collateral and the proceeds together must reach, and `min_collateral_tao` is
    the least collateral that meets it now. The cover moves with the price, so
    lock more than the minimum.

    Raises the chain error that stops the open, such as `ShortingDisabled`,
    `SubnetNotInEmission`, `BelowMinNotional` or `ShortInterestCapExceeded`.
    """
    rao = Balance.from_amount(amount_alpha, netuid).rao
    quote = quote_or_raise(
        await lending_runtime(view, api.LendingRuntimeApi.quote_open_short, [netuid, rao])
    )
    return {
        "netuid": netuid,
        "amount_alpha": view.balance(rao, netuid),
        "proceeds_tao": view.balance(int(quote["proceeds"]), 0),
        "debt_value_tao": view.balance(int(quote["notional"]), 0),
        "cover_tao": view.balance(int(quote["cover"]), 0),
        "min_collateral_tao": view.balance(int(quote["min_collateral"]), 0),
    }


@read(
    "quote_close_short",
    {"netuid": "integer", "coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"netuid": "Subnet of the short.", "coldkey_ss58": "Coldkey holding the short."},
)
async def quote_close_short(view, netuid: int, coldkey_ss58: str) -> dict:
    """What closing a coldkey's short would do now.

    `interest_tao` is the interest the close settles first, from the collateral;
    it is burned.
    `buyback_cost_tao` is what buying the owed alpha back would cost.
    `refund_tao` is what the holder would get back: the collateral and the
    proceeds, less the interest and the cost.

    Raises the chain error that stops the close, such as `NoPosition` or
    `CloseInsolvent` (the position cannot pay for the buy-back).
    """
    quote = quote_or_raise(
        await lending_runtime(view, api.LendingRuntimeApi.quote_close_short, [coldkey_ss58, netuid])
    )
    return {
        "netuid": netuid,
        "interest_tao": view.balance(int(quote["interest"]), 0),
        "buyback_cost_tao": view.balance(int(quote["cost"]), 0),
        "refund_tao": view.balance(int(quote["refund"]), 0),
    }


@read(
    "quote_open_long",
    {"netuid": "integer", "amount_tao": "number", "collateral_alpha": "number"},
    category=CATEGORY,
    param_docs={
        "netuid": "Subnet to open the long on.",
        "amount_tao": "TAO the long borrows from the pool.",
        "collateral_alpha": "Alpha the long would lock. Omit to ask for the least collateral.",
    },
)
async def quote_open_long(
    view, netuid: int, amount_tao: float, collateral_alpha: float = 0.0
) -> dict:
    """What a long that borrows `amount_tao` would do now, and the collateral it needs.

    `lifted_alpha` is the alpha the chain takes out of the pool with the TAO, so
    that the price does not move. `required_alpha` is what the collateral and the
    lifted alpha together must reach (the cover): 0 when the cover check is off,
    None when no collateral covers this amount. `min_collateral_alpha` is a
    collateral that meets the cover now (None when none does). `covered` says
    whether `collateral_alpha` meets it. The cover moves with the pool, so lock
    more than the minimum.

    Raises the chain error that stops the open, such as `LongingDisabled`,
    `SubnetNotInEmission`, `BelowMinNotional` or `LongInterestCapExceeded`.
    """
    lifted_tao = Balance.from_tao(amount_tao).rao
    collateral = Balance.from_amount(collateral_alpha, netuid).rao
    quote = quote_or_raise(
        await lending_runtime(
            view, api.LendingRuntimeApi.quote_open_long, [netuid, lifted_tao, collateral]
        )
    )
    lifted = int(quote["lifted_alpha"])
    required = int(quote["required_alpha"])
    coverable = required < U64_MAX
    return {
        "netuid": netuid,
        "amount_tao": view.balance(lifted_tao, 0),
        "lifted_alpha": view.balance(lifted, netuid),
        "required_alpha": view.balance(required, netuid) if coverable else None,
        "min_collateral_alpha": view.balance(max(required - lifted, 0), netuid)
        if coverable
        else None,
        "covered": coverable and collateral + lifted >= required,
    }


@read(
    "quote_close_long",
    {"netuid": "integer", "coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={"netuid": "Subnet of the long.", "coldkey_ss58": "Coldkey holding the long."},
)
async def quote_close_long(view, netuid: int, coldkey_ss58: str) -> dict:
    """What closing a coldkey's long would do now.

    `interest_tao` is the interest the close settles first, and
    `interest_alpha_sold` is the collateral it would sell to pay it. `repay_tao`
    is the borrowed TAO the close takes from the holder's free balance.
    `collateral_returned_alpha` is the collateral that goes back to the holder's
    stake. `lifted_alpha` is the alpha the close puts back into the pool.

    Raises the chain error that stops the close, such as `NoPosition`. A close
    of a long is never stopped by its interest.
    """
    quote = quote_or_raise(
        await lending_runtime(view, api.LendingRuntimeApi.quote_close_long, [coldkey_ss58, netuid])
    )
    return {
        "netuid": netuid,
        "interest_tao": view.balance(int(quote["interest_burned"]), 0),
        "interest_alpha_sold": view.balance(int(quote["alpha_sold"]), netuid),
        "repay_tao": view.balance(int(quote["lifted_tao"]), 0),
        "collateral_returned_alpha": view.balance(int(quote["collateral_returned"]), netuid),
        "lifted_alpha": view.balance(int(quote["lifted_alpha"]), netuid),
    }


@read(
    "quote_open_buy_long",
    {"netuid": "integer", "amount_tao": "number", "collateral_alpha": "number"},
    category=CATEGORY,
    param_docs={
        "netuid": "Subnet to open the buying long on.",
        "amount_tao": "TAO the pool lends. The open spends it on alpha.",
        "collateral_alpha": "Alpha the long would lock. Omit to ask for the least collateral.",
    },
)
async def quote_open_buy_long(
    view, netuid: int, amount_tao: float, collateral_alpha: float = 0.0
) -> dict:
    """What a buying long that borrows `amount_tao` would do now.

    `bought_alpha` is the alpha the borrowed TAO would buy from the pool, swap
    fee included; the open locks it with the collateral. `lifted_alpha` is the
    alpha the chain takes out of the pool with the TAO. `required_alpha` is what
    the collateral and the lifted alpha together must reach (the cover): 0 when
    the cover check is off, None when no collateral covers this amount. The
    bought alpha does not count towards the cover. `min_collateral_alpha` is a
    collateral that meets the cover now (None when none does). `covered` says
    whether `collateral_alpha` meets it.

    Raises the chain error that stops the open, such as `BuyLongingDisabled`,
    `SubnetNotInEmission`, `BelowMinNotional` or `LongInterestCapExceeded`.
    """
    lifted_tao = Balance.from_tao(amount_tao).rao
    collateral = Balance.from_amount(collateral_alpha, netuid).rao
    quote = quote_or_raise(
        await lending_runtime(
            view, api.LendingRuntimeApi.quote_open_buy_long, [netuid, lifted_tao, collateral]
        )
    )
    lifted = int(quote["lifted_alpha"])
    required = int(quote["required_alpha"])
    coverable = required < U64_MAX
    return {
        "netuid": netuid,
        "amount_tao": view.balance(lifted_tao, 0),
        "bought_alpha": view.balance(int(quote["alpha_bought"]), netuid),
        "lifted_alpha": view.balance(lifted, netuid),
        "required_alpha": view.balance(required, netuid) if coverable else None,
        "min_collateral_alpha": view.balance(max(required - lifted, 0), netuid)
        if coverable
        else None,
        "covered": coverable and collateral + lifted >= required,
    }


@read(
    "quote_close_buy_long",
    {"netuid": "integer", "coldkey_ss58": "string"},
    category=CATEGORY,
    param_docs={
        "netuid": "Subnet of the buying long.",
        "coldkey_ss58": "Coldkey holding the buying long.",
    },
)
async def quote_close_buy_long(view, netuid: int, coldkey_ss58: str) -> dict:
    """What closing a coldkey's buying long would do now.

    `interest_tao` is the interest the close settles first, and
    `interest_alpha_sold` is the locked alpha it would sell to pay it.
    `repay_tao` is the borrowed TAO the close puts back into the pool, and
    `repay_alpha_sold` is the locked alpha it would sell for it. No TAO is taken
    from the free balance. `collateral_returned_alpha` is the alpha that goes to
    the holder's stake. `lifted_alpha` is the alpha the close puts back into the
    pool.

    Raises the chain error that stops the close, such as `NoPosition`, or
    `CloseInsolvent` when the locked alpha does not sell for the borrowed TAO.
    """
    quote = quote_or_raise(
        await lending_runtime(
            view, api.LendingRuntimeApi.quote_close_buy_long, [coldkey_ss58, netuid]
        )
    )
    return {
        "netuid": netuid,
        "interest_tao": view.balance(int(quote["interest_burned"]), 0),
        "interest_alpha_sold": view.balance(int(quote["interest_alpha_sold"]), netuid),
        "repay_tao": view.balance(int(quote["lifted_tao"]), 0),
        "repay_alpha_sold": view.balance(int(quote["alpha_sold"]), netuid),
        "collateral_returned_alpha": view.balance(int(quote["collateral_returned"]), netuid),
        "lifted_alpha": view.balance(int(quote["lifted_alpha"]), netuid),
    }
