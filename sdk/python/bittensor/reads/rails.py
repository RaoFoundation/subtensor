"""Canonical rails reads: tUSD, the tUSD/TAO pool, the token registry, and bridge orders."""

from __future__ import annotations

from typing import Optional

from .._generated import constants
from .._generated import runtime_apis as api
from .._generated import storage as st
from ..balance import Balance
from ..intents._money import tusd_amount, tusd_from_units, tusd_units
from ..result import BittensorError, chain_error_from_dispatch
from .base import read, utf8_text

# The virtual shares of every bin of the pool (`pallet_liquidity_book::VIRTUAL_SHARES`).
VIRTUAL_SHARES = 1_000_000

# The scale of prices (tUSD per TAO) and of an alpha token's rate.
_PRICE_SCALE = 10**9
_RATE_SCALE = 10**18
_PPM = 1_000_000

# What became of an order, by the variant of its receipt.
_OUTCOMES = {
    "Settled": "settled",
    "Refunded": "refunded",
    "Rejected": "rejected",
    "Skipped": "skipped",
}


def _price(value) -> Optional[float]:
    return None if value is None else int(value) / _PRICE_SCALE


def _asset(asset) -> tuple[str, Optional[int]]:
    """A registry asset as its kind and, for an alpha token or a basket token, the
    netuid or the basket's id."""
    if isinstance(asset, dict):
        (kind, value), *_ = asset.items()
        return kind.lower(), None if value is None else int(value)
    return str(asset).lower(), None


def _permill(value) -> float:
    """Parts per million as a fraction."""
    return int(value) / 1_000_000


@read(
    "tusd_balance",
    {"coldkey_ss58": "string"},
    category="Canonical rails",
    param_docs={"coldkey_ss58": "Account holding the tUSD."},
)
async def tusd_balance(view, coldkey_ss58: str) -> str:
    """The tUSD an account holds, as an exact decimal string.

    tUSD is the chain's dollar: bridges mint it one for one against a
    stablecoin they lock on another chain.
    """
    return tusd_from_units(await view.query(st.Tusd.Balances, [coldkey_ss58]) or 0)


@read("canonical_pool", {}, category="Canonical rails")
async def canonical_pool(view) -> dict:
    """The canonical tUSD/TAO pool: a Liquidity Book of price bins.

    `price_usd` is the price of the active bin, tUSD per TAO, and `twap_usd`
    the price averaged over the last period, which values credits; `twap_usd`
    is None until the pool has a full period of history. `bin_step` is the
    step between two bins' prices, as a fraction. `base_fee` is the swap fee
    when the price is calm; a variable part grows with volatility. One swap
    may pay in at most `max_swap_fraction` of the value of the reserve it
    buys from, and each direction at most `window_fraction` of it over
    `window_blocks` blocks.
    """
    view = await view.at()
    enabled = await view.query(st.LiquidityBook.Enabled)
    tao = int(await view.query(st.LiquidityBook.ReserveTao) or 0)
    tusd = int(await view.query(st.LiquidityBook.ReserveTusd) or 0)
    active = int(await view.query(st.LiquidityBook.ActiveId) or 0)
    fees = await view.query(st.LiquidityBook.Fees)
    caps = await view.query(st.LiquidityBook.Caps)
    step = int(await view.constant(constants.LiquidityBook.BinStep))
    spot = await view.runtime(api.LiquidityBookApi.spot_price, [])
    twap = await view.runtime(api.LiquidityBookApi.twap_price, [])
    return {
        "enabled": bool(enabled),
        "reserve_tao": view.balance(tao, 0),
        "reserve_tusd": tusd_from_units(tusd),
        "active_bin": active,
        "bin_step": step / 10_000,
        "price_usd": _price(spot),
        "twap_usd": _price(twap),
        "base_fee": int(fees["base_factor"]) * step / 100_000_000,
        "max_swap_fraction": int(caps["per_swap"]) / _PPM,
        "window_fraction": int(caps["per_window"]) / _PPM,
        "window_blocks": int(caps["window"]),
    }


async def pool_positions(view, coldkey_ss58: str) -> list[dict]:
    """The bins where ``coldkey_ss58`` has shares, with what each part redeems now."""
    rows = await view.query_map(st.LiquidityBook.Positions, [coldkey_ss58])
    positions = []
    for key, shares in rows:
        shares = int(shares or 0)
        if not shares:
            continue
        bin_id = int(key[-1] if isinstance(key, (list, tuple)) else key)
        record = await view.query(st.LiquidityBook.Bins, [bin_id])
        total = int(record["shares"]) if record else 0
        positions.append(
            {
                "bin": bin_id,
                "shares": shares,
                # The bin pays out as if its virtual shares were held too, as the chain does.
                "tao": int(record["tao"]) * shares // (total + VIRTUAL_SHARES) if total else 0,
                "tusd": int(record["tusd"]) * shares // (total + VIRTUAL_SHARES) if total else 0,
            }
        )
    return sorted(positions, key=lambda p: p["bin"])


@read(
    "pool_shares",
    {"coldkey_ss58": "string"},
    category="Canonical rails",
    param_docs={"coldkey_ss58": "Account holding the shares."},
)
async def pool_shares(view, coldkey_ss58: str) -> dict:
    """An account's liquidity in the canonical pool and what it redeems now.

    The pool keeps liquidity in bins of one price each. `bins` lists the bins
    where the account has shares; `tao` and `tusd` are what all of them
    redeem now, which grows with the swap fees the pool earns.
    """
    view = await view.at()
    positions = await pool_positions(view, coldkey_ss58)
    return {
        "bins": [p["bin"] for p in positions],
        "tao": view.balance(sum(p["tao"] for p in positions), 0),
        "tusd": tusd_from_units(sum(p["tusd"] for p in positions)),
    }


@read(
    "quote_pool_swap",
    {"sell": "string", "amount": "number"},
    category="Canonical rails",
    param_docs={
        "sell": "The asset sold: tusd or tao.",
        "amount": "How much of the sold asset.",
    },
)
async def quote_pool_swap(view, sell: str, amount: float) -> dict:
    """What a swap in the canonical pool would pay now, after its fee.

    `receive` is in the other asset: tUSD as an exact decimal string when TAO
    is sold, TAO when tUSD is sold. The pool's caps can still refuse a swap of
    this size; `swap_pool` reports that when it plans the call.
    """
    asset = str(sell).strip().lower()
    if asset == "tao":
        units = Balance.from_tao(amount).rao
        quote = await view.runtime(api.LiquidityBookApi.quote_tao_for_tusd, [units])
        receive = None if quote is None else tusd_from_units(quote)
    elif asset == "tusd":
        units = tusd_units(tusd_amount(amount))
        quote = await view.runtime(api.LiquidityBookApi.quote_tusd_for_tao, [units])
        receive = None if quote is None else view.balance(int(quote), 0)
    else:
        raise BittensorError(f"sell is tusd or tao; got {sell!r}.")
    if receive is None:
        raise BittensorError("the pool cannot make this swap: it is empty, or pays nothing")
    return {"sell": asset, "amount": amount, "receive": receive}


@read("bridges", {}, category="Canonical rails")
async def bridges(view) -> list[dict]:
    """Every bridge that may mint tUSD: its chain, portal, caps and what it has outstanding.

    `outstanding_tusd` is the tUSD the bridge minted and has not burned: the
    stablecoin its vault must hold. `mint_cap_tusd` bounds it. `tao_supply`
    and `tao_cap` are the canonical TAO on the bridge's chain and its cap.

    `order_limit`, `order_slots` and `max_order_slots` say how many orders the
    bridge's chain may send. The portal on the other chain sends the orders
    whose number is below `order_limit`, and no other. `next_order` is the
    number of the next order that the hub takes, so `order_slots`, the
    difference, counts the order slots that are out. A slot is the hub's
    promise to answer one order: it keeps a place in the bridge's queue for
    the answer. The hub raises the limit so that up to `max_order_slots` are
    out, as far as the queue has room, and never lowers it. Anyone can have
    the hub send the limit alone (`Rails.grant_slots`).

    `messages_waiting` counts the hub's messages to the bridge's chain that
    are not delivered yet; a relayer delivers each once the bridge validators
    signed it.
    """
    view = await view.at()
    rows = await view.query_map(st.Tusd.Bridges)
    records = []
    for key, bridge in rows:
        bridge_id = int(key[0] if isinstance(key, (list, tuple)) else key)
        route = bridge["route"]
        outstanding = await view.query(st.Tusd.BridgeOutstanding, [bridge_id])
        tao_supply = await view.query(st.Rails.TaoSupply, [bridge_id])
        tao_cap = await view.query(st.Rails.TaoCap, [bridge_id])
        next_order = await view.query(st.Rails.NextOrder, [bridge_id])
        order_limit = int(await view.query(st.Rails.OrderLimit, [bridge_id]) or 0)
        max_order_slots = await view.query(st.Rails.MaxOrderSlots, [bridge_id])
        waiting = list(await view.query_map(st.Rails.Outbox, [bridge_id]))
        records.append(
            {
                "bridge": bridge_id,
                "enabled": bool(bridge["enabled"]),
                "origin": route["origin"],
                "domain": int(route["domain"]),
                "portal": str(route["portal"]),
                "stablecoin": str(route["asset"]),
                "outstanding_tusd": tusd_from_units(outstanding or 0),
                "mint_cap_tusd": tusd_from_units(bridge["mint_cap"]),
                "tao_supply": view.balance(int(tao_supply or 0), 0),
                "tao_cap": view.balance(int(tao_cap or 0), 0),
                "next_order": int(next_order or 0),
                "order_limit": order_limit,
                "order_slots": max(order_limit - int(next_order or 0), 0),
                "max_order_slots": int(max_order_slots or 0),
                "messages_waiting": len(waiting),
            }
        )
    return sorted(records, key=lambda record: record["bridge"])


@read("rails_tokens", {}, category="Canonical rails")
async def rails_tokens(view) -> list[dict]:
    """The registry of canonical tokens: which contract on which chain stands for which asset.

    One row per bridge and asset. `asset` is `stable`, `tao`, `alpha` or
    `basket`, with the subnet of an alpha token in `netuid` and the id of a
    validator basket in `basket`. For an alpha token, `rate` is the alpha that
    one token is worth now; for a basket token, the TAO. `supply` is the tokens
    outstanding on that bridge's chain. A token never rebases: its rate grows.
    `rate` is None once the subnet was dissolved and the token only redeems
    TAO.
    """
    view = await view.at()
    rows = await view.query_map(st.Rails.Tokens)
    records = []
    for key, token in rows:
        bridge_id, asset = int(key[0]), key[1]
        kind, number = _asset(asset)
        record = {
            "bridge": bridge_id,
            "asset": kind,
            "netuid": number if kind == "alpha" else None,
            "basket": number if kind == "basket" else None,
            "symbol": utf8_text(token["symbol"]),
            "name": utf8_text(token["name"]),
            "address": str(token["address"]),
            "rate": None,
            "supply": None,
        }
        if kind == "alpha":
            rate = await view.runtime(api.RailsApi.alpha_rate, [number])
            supply = await view.query(st.Rails.AlphaSupply, [number, bridge_id])
        elif kind == "basket":
            rate = await view.runtime(api.RailsApi.basket_rate, [number])
            supply = await view.query(st.Rails.BasketSupply, [number, bridge_id])
        else:
            records.append(record)
            continue
        record["rate"] = None if rate is None else int(rate) / _RATE_SCALE
        record["supply"] = tusd_from_units(supply or 0)
        records.append(record)
    return sorted(
        records,
        key=lambda r: (r["bridge"], r["asset"], r["netuid"] or 0, r["basket"] or 0),
    )


async def _bridge_or_first(view, bridge: Optional[int]) -> int:
    """``bridge``, or the first enabled bridge."""
    if bridge is not None:
        return bridge
    rows = await view.query_map(st.Tusd.Bridges)
    ids = sorted(
        int(key[0] if isinstance(key, (list, tuple)) else key)
        for key, record in rows
        if record["enabled"]
    )
    if not ids:
        raise BittensorError("no bridge is enabled")
    return ids[0]


def _status(value) -> str:
    """A status enum of the hub as snake case: `SalesOnly` -> `sales_only`."""
    name = next(iter(value)) if isinstance(value, dict) else str(value)
    return "".join("_" + c.lower() if c.isupper() else c for c in name).lstrip("_")


@read(
    "rails_baskets",
    {"bridge": "integer"},
    category="Canonical rails",
    param_docs={
        "bridge": "Id of the bridge whose tokens to show. Optional: the first enabled bridge."
    },
)
async def rails_baskets(view, bridge: Optional[int] = None) -> list[dict]:
    """The validator baskets: TAO staked on root at a root validator, as a bridge lists them.

    The hub opens a basket for each validator on root, with all its stake at
    that validator, named "beta" and the validator's identity. A basket's
    token on another chain is one share of it. `rate` is the TAO that one
    share is worth now: it grows as the stake earns, and the number of shares
    stands still. `held` is what the basket holds, staked and idle, and `cap`
    the most it may hold after a purchase. `token` is its token on the
    bridge's chain, if it is listed there.

    `status` says what the basket takes on the bridge: `open` (purchases and
    sales), `sales_only` (its validator left root or is held back), `full`
    (it holds its cap), `impaired` (its stake moved; it takes nothing until the
    hub follows its validator) or `not_listed`.

    `validators` lists each validator with its identity's `name`, its `weight`
    and what is `staked` there. Amounts are exact decimal strings in TAO.
    """
    view = await view.at()
    bridge_id = await _bridge_or_first(view, bridge)
    views = await view.runtime(api.RailsApi.baskets, [bridge_id])
    records = [
        {
            "bridge": bridge_id,
            "basket": int(b["basket"]),
            "name": utf8_text(b["name"]),
            "symbol": utf8_text(b["symbol"]),
            "token": None if b["token"] is None else str(b["token"]),
            "rate": int(b["rate"]) / _RATE_SCALE,
            "held": tusd_from_units(b["held"]),
            "cap": tusd_from_units(b["cap"]),
            "status": _status(b["status"]),
            "validators": [
                {
                    "validator": str(v["validator"]),
                    "name": utf8_text(v["name"]),
                    "weight": _permill(v["weight"]),
                    "staked": tusd_from_units(v["staked"]),
                }
                for v in b["validators"]
            ],
        }
        for b in views
    ]
    return sorted(records, key=lambda record: record["basket"])


@read(
    "rails_markets",
    {"bridge": "integer"},
    category="Canonical rails",
    param_docs={
        "bridge": "Id of the bridge whose tokens to show. Optional: the first enabled bridge."
    },
)
async def rails_markets(view, bridge: Optional[int] = None) -> list[dict]:
    """The subnets' alpha tokens that a bridge lists, and what their markets take.

    The hub opens a market by itself for each subnet that qualifies, and lists
    its token on every bridge. `status` is `open` (purchases and sales),
    `sales_only` (the subnet's pool is too thin, or it is held back) or
    `winding_down` (the subnet was dissolved: holders sell what is left).
    `rate` is the alpha that one token is worth now, or None while the market
    winds down. `netuid` is the market's id, which the spokes know it by;
    `subnet` is the netuid of its subnet. They differ for a netuid that was
    registered again: its new subnet has a market of another id.
    """
    view = await view.at()
    bridge_id = await _bridge_or_first(view, bridge)
    views = await view.runtime(api.RailsApi.markets, [bridge_id])
    records = []
    for m in views:
        netuid = int(m["netuid"])
        rate = await view.runtime(api.RailsApi.alpha_rate, [netuid])
        token = m["token"]
        records.append(
            {
                "bridge": bridge_id,
                "netuid": netuid,
                "subnet": int(m.get("subnet", netuid)),
                "symbol": utf8_text(token["symbol"]),
                "name": utf8_text(token["name"]),
                "token": str(token["address"]),
                "rate": None if rate is None else int(rate) / _RATE_SCALE,
                "status": _status(m["status"]),
            }
        )
    return sorted(records, key=lambda record: record["netuid"])


@read(
    "bridge_order",
    {"bridge": "integer", "nonce": "integer"},
    category="Canonical rails",
    param_docs={
        "bridge": "Id of the bridge the order came through.",
        "nonce": "The order's sequence number at its portal.",
    },
)
async def bridge_order(view, bridge: int, nonce: int) -> dict:
    """What became of an order that a portal sent to the hub.

    `status` is `pending` (the hub has not taken it yet), `settled`,
    `refunded` (the portal returns what it took; `error` says why),
    `rejected`, `skipped`, or `unknown` when the hub has taken the order but
    no longer keeps its receipt. `amount_out` is what a settled order
    delivered, with 9 decimals, and `block` where the hub disposed of it.
    """
    view = await view.at()
    next_order = int(await view.query(st.Rails.NextOrder, [bridge]) or 0)
    receipt = await view.query(st.Rails.Receipts, [bridge, nonce])
    record = {
        "bridge": bridge,
        "nonce": nonce,
        "status": "pending" if nonce >= next_order else "unknown",
        "amount_out": None,
        "error": None,
        "block": None,
    }
    if receipt is None:
        return record
    outcome = receipt["outcome"]
    kind, value = next(iter(outcome.items())) if isinstance(outcome, dict) else (outcome, None)
    record["status"] = _OUTCOMES.get(str(kind), str(kind).lower())
    record["block"] = int(receipt["block"])
    if isinstance(value, dict):
        if "amount_out" in value:
            record["amount_out"] = tusd_from_units(value["amount_out"])
        if "error" in value:
            record["error"] = str(chain_error_from_dispatch(value["error"]))
    return record


@read(
    "credits_spent",
    {
        "netuid": "integer",
        "service_hotkey_ss58": "string",
        "chain_id": "integer",
        "payer_address": "string",
    },
    category="Canonical rails",
    param_docs={
        "netuid": "Subnet of the service.",
        "service_hotkey_ss58": "Hotkey of the service.",
        "chain_id": "EIP-155 id of the chain the payer paid on (Base is 8453).",
        "payer_address": "0x address on that chain that the credits were bought for.",
    },
)
async def credits_spent(
    view, netuid: int, service_hotkey_ss58: str, chain_id: int, payer_address: str
) -> str:
    """The gamma that payments through the rails spent at a service for a payer.

    The payer is an address on one chain: the chain id and the address
    together. The same address on another chain is another payer, with a total
    of its own: a contract wallet at an address on one chain says nothing about
    who controls that address on another.

    An exact decimal string. It only grows, until the subnet is dissolved. A
    service credits a payer by the growth of this total, read at a finalized
    block.
    """
    spent = await view.query(
        st.SubtensorModule.GammaSpentByPayer,
        [
            netuid,
            service_hotkey_ss58,
            {"Evm": {"chain_id": int(chain_id), "address": payer_address}},
        ],
    )
    return tusd_from_units(spent or 0)


def _chain(origin) -> dict:
    """An origin chain as the runtime takes it: ``{"Evm": 8453}``, or a bare variant
    name as ``{"Bittensor": None}``."""
    return origin if isinstance(origin, dict) else {str(origin): None}


def _chain_name(origin) -> str:
    """An origin chain as text: ``evm:8453``, ``svm:1399811149``, ``bittensor``."""
    if isinstance(origin, dict):
        (kind, value), *_ = origin.items()
        return kind.lower() if value is None else f"{kind.lower()}:{value}"
    return str(origin).lower()


@read(
    "bridge_limits",
    {"bridge": "integer", "netuid": "integer", "basket": "integer"},
    category="Canonical rails",
    param_docs={
        "bridge": "Id of a bridge of the chain.",
        "netuid": "Subnet whose hourly rate to show with the chain's. Optional.",
        "basket": "Validator basket whose windows to show with the chain's. Optional.",
    },
)
async def bridge_limits(
    view, bridge: int, netuid: Optional[int] = None, basket: Optional[int] = None
) -> dict:
    """The limits on what the bridges of one chain carry, in dollars, and what is left.

    The limits belong to the chain of `bridge` and are shared by every bridge
    of that chain. The hub's admin sets them (`Rails.set_bridge_limits`), and
    each portal keeps a copy of `version` so that it can refuse a deposit
    before it takes the funds.

    `escrow_cap` is the most of the stablecoin that the chain's portals may
    hold for the hub, and `escrow` what they hold now. `min_deposit` is the
    least and `per_message` the most that one deposit locks; `per_message`
    also bounds every other message. `chain_hourly` is the hourly rate of the
    chain and `netuid_hourly` that of each subnet, for each direction.
    `basket_hourly` is the hourly rate of each validator basket, and
    `basket_cap` the most that the tokens of one basket on the chain may be
    worth. `room_in` and `room_out` are what the chain's windows admit now: a
    window gives back what it admitted evenly over one hour. With `netuid`,
    the record also has the subnet's rate (`subnet_hourly`, its own or the one
    of every subnet) and what its windows admit now. With `basket`, it has
    what the windows of that basket admit now.

    Amounts are exact decimal strings in dollars. The hub counts the
    stablecoin and tUSD at their face, and TAO at the higher of the pool's
    price over time and the oracle's price. A sale for the stablecoin counts
    on the way out at no less than it pays.
    """
    view = await view.at()
    record = await view.query(st.Tusd.Bridges, [bridge])
    if record is None:
        raise BittensorError(f"no bridge {bridge}")
    chain = _chain(record["route"]["origin"])
    limits, version = await view.runtime(api.RailsApi.bridge_limits, [chain])

    async def room(subnet: Optional[int], direction: str) -> str:
        available = await view.runtime(
            api.RailsApi.bridge_limit_available, [chain, subnet, direction]
        )
        return tusd_from_units(available or 0)

    result = {
        "bridge": bridge,
        "chain": _chain_name(chain),
        "version": int(version),
        "escrow_cap": tusd_from_units(limits["escrow_cap"]),
        "escrow": tusd_from_units(await view.runtime(api.RailsApi.chain_escrow, [chain]) or 0),
        "min_deposit": tusd_from_units(limits["min_deposit"]),
        "per_message": tusd_from_units(limits["per_message"]),
        "chain_hourly": tusd_from_units(limits["chain_hourly"]),
        "netuid_hourly": tusd_from_units(limits["netuid_hourly"]),
        "basket_hourly": tusd_from_units(limits["basket_hourly"]),
        "basket_cap": tusd_from_units(limits["basket_cap"]),
        "room_in": await room(None, "Inbound"),
        "room_out": await room(None, "Outbound"),
    }
    if basket is not None:

        async def basket_room(direction: str) -> str:
            available = await view.runtime(
                api.RailsApi.basket_limit_available, [chain, basket, direction]
            )
            return tusd_from_units(available or 0)

        result.update(
            {
                "basket": basket,
                "basket_room_in": await basket_room("Inbound"),
                "basket_room_out": await basket_room("Outbound"),
            }
        )
    if netuid is not None:
        own = await view.query(st.Rails.NetuidLimits, [chain, netuid])
        result.update(
            {
                "netuid": netuid,
                "subnet_hourly": tusd_from_units(limits["netuid_hourly"] if own is None else own),
                "subnet_has_own_rate": own is not None,
                "subnet_room_in": await room(netuid, "Inbound"),
                "subnet_room_out": await room(netuid, "Outbound"),
            }
        )
    return result
