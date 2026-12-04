"""Canonical rails reads: tUSD, the tUSD/TAO pool, the token registry, and bridge orders."""

from __future__ import annotations

from typing import Optional

from .._generated import runtime_apis as api
from .._generated import storage as st
from ..balance import Balance
from ..intents._money import tusd_amount, tusd_from_units, tusd_units
from ..result import BittensorError, chain_error_from_dispatch
from .base import read, utf8_text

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


def _carried_limit(message) -> Optional[int]:
    """The order limit that a message of the hub takes to its portal, if it takes one."""
    if not isinstance(message, dict):
        return None
    (kind, fields), *_ = message.items()
    if kind == "Credit":
        return int(fields["order_limit"])
    if kind == "OrderLimit":
        return int(fields["limit"])
    return None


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


def _constituents(validators, stakes: dict[str, int]) -> list[dict]:
    """The validators of a basket's list, with what the basket has staked at each."""
    return [
        {
            "validator": str(v["validator"]),
            "weight": _permill(v["weight"]),
            "max_share": _permill(v["max_share"]),
            "max_stake": tusd_from_units(v["max_stake"]),
            "staked": tusd_from_units(stakes.get(str(v["validator"]), 0)),
        }
        for v in validators
    ]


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
    """The canonical tUSD/TAO pool: its reserves, prices, fee, caps and whether it is on.

    `price_usd` is the pool's spot price of a TAO and `twap_usd` its price
    averaged over the last period, which values credits; `twap_usd` is None
    until the pool has a full period of history. `fee` is the swap fee as a
    fraction. One swap may pay in at most `max_swap_fraction` of the paying
    reserve, and each direction at most `window_fraction` of it over
    `window_blocks` blocks.
    """
    view = await view.at()
    enabled = await view.query(st.CanonicalPool.Enabled)
    tao = int(await view.query(st.CanonicalPool.ReserveTao) or 0)
    tusd = int(await view.query(st.CanonicalPool.ReserveTusd) or 0)
    shares = int(await view.query(st.CanonicalPool.TotalShares) or 0)
    fee = int(await view.query(st.CanonicalPool.Fee) or 0)
    caps = await view.query(st.CanonicalPool.Caps)
    spot = await view.runtime(api.CanonicalPoolApi.spot_price, [])
    twap = await view.runtime(api.CanonicalPoolApi.twap_price, [])
    return {
        "enabled": bool(enabled),
        "reserve_tao": view.balance(tao, 0),
        "reserve_tusd": tusd_from_units(tusd),
        "total_shares": shares,
        "price_usd": _price(spot),
        "twap_usd": _price(twap),
        "fee": fee / _PPM,
        "max_swap_fraction": int(caps["per_swap"]) / _PPM,
        "window_fraction": int(caps["per_window"]) / _PPM,
        "window_blocks": int(caps["window"]),
    }


@read(
    "pool_shares",
    {"coldkey_ss58": "string"},
    category="Canonical rails",
    param_docs={"coldkey_ss58": "Account holding the shares."},
)
async def pool_shares(view, coldkey_ss58: str) -> dict:
    """An account's shares of the canonical pool and what they redeem now.

    `tao` and `tusd` are the parts of the reserves that `shares` redeem,
    which grow with the swap fees the pool earns.
    """
    view = await view.at()
    shares = int(await view.query(st.CanonicalPool.Shares, [coldkey_ss58]) or 0)
    total = int(await view.query(st.CanonicalPool.TotalShares) or 0)
    tao = int(await view.query(st.CanonicalPool.ReserveTao) or 0)
    tusd = int(await view.query(st.CanonicalPool.ReserveTusd) or 0)
    return {
        "shares": shares,
        "total_shares": total,
        "tao": view.balance(tao * shares // total if total else 0, 0),
        "tusd": tusd_from_units(tusd * shares // total if total else 0),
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
        quote = await view.runtime(api.CanonicalPoolApi.quote_tao_for_tusd, [units])
        receive = None if quote is None else tusd_from_units(quote)
    elif asset == "tusd":
        units = tusd_units(tusd_amount(amount))
        quote = await view.runtime(api.CanonicalPoolApi.quote_tusd_for_tao, [units])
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

    The last eight fields say who pays for the hub's messages to the bridge's
    chain. `message_account` holds the TAO for them, and `message_budget` is
    what it can pay: its balance less the existential deposit. `message_reserve`
    is what the hub sets aside for each message, or None while it is not set,
    and `message_ceiling` is the most the hub pays for one: above the reserve
    it pays from what the account can spare. `messages_waiting` is how many
    have not left the hub. `messages_deferred` lists the numbers of those
    among them that are deferred: they left the line because the transport
    charged more for them than was paid, or the gateway could not hand them
    over, and the gateway sends each one when somebody asks it to (`btcli
    bridge flush --message`).

    `order_limit`, `order_slots` and `max_order_slots` say how many orders the
    bridge's chain may send. The portal on the other chain sends the orders
    whose number is below `order_limit`, and no other. `next_order` is the
    number of the next order that the hub takes, so `order_slots`, the
    difference, counts the order slots that are out. A slot is the hub's
    promise to answer one order: the hub keeps a place in the bridge's queue
    and a reserve in the account for that answer. The portal holds the slots,
    or the limit that gives them is on its way to it, or an order that used
    one is on its way to the hub.

    The hub raises the limit so that up to `max_order_slots` are out, as far
    as the queue and the account have room, and never lowers it. Each payment
    to the portal takes the limit along. The limit is a total, so a message
    that is late or lost costs the portal no slot: the next one says the same
    or more. `order_limit_waiting` is the highest limit that a message still
    in the hub carries, or None if none carries one: while it is
    `order_limit`, the portal gets the limit when that message leaves. Anyone
    can have the hub send the limit alone (`Rails.grant_slots`, which costs
    the caller `message_ceiling`, paid into the account) and anyone can pay
    into the account (`Rails.fund_messages`).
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
        reserve = await view.query(st.Rails.MessageReserve, [bridge_id])
        ceiling = await view.query(st.Rails.MessageCeiling, [bridge_id])
        account = await view.runtime(api.RailsApi.message_account, [bridge_id])
        budget = await view.runtime(api.RailsApi.message_budget, [bridge_id])
        order_limit = int(await view.query(st.Rails.OrderLimit, [bridge_id]) or 0)
        max_order_slots = await view.query(st.Rails.MaxOrderSlots, [bridge_id])
        tail = int(await view.query(st.Rails.NextMessage, [bridge_id]) or 0)
        head = int(await view.query(st.Rails.NextOutbound, [bridge_id]) or 0)
        # The hub keeps every message that has not left. Those below the head of the
        # line are deferred.
        waiting = list(await view.query_map(st.Rails.Outbox, [bridge_id]))
        nonces = (int(k[-1] if isinstance(k, (list, tuple)) else k) for k, _ in waiting)
        deferred = sorted(nonce for nonce in nonces if nonce < head)
        carried = [_carried_limit(message) for _, message in waiting]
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
                "message_reserve": None if reserve is None else view.balance(int(reserve), 0),
                "message_ceiling": view.balance(int(ceiling or 0), 0),
                "message_account": str(account),
                "message_budget": view.balance(int(budget or 0), 0),
                "order_slots": max(order_limit - int(next_order or 0), 0),
                "order_limit_waiting": max(
                    (limit for limit in carried if limit is not None), default=None
                ),
                "max_order_slots": int(max_order_slots or 0),
                "messages_waiting": tail - head + len(deferred),
                "messages_deferred": deferred,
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


@read("rails_baskets", {}, category="Canonical rails")
async def rails_baskets(view) -> list[dict]:
    """The validator baskets: TAO staked on root at a weighted set of validators.

    One row per basket. A basket's token on another chain is one share of it.
    `rate` is the TAO that one share is worth now: it grows as the stake earns,
    and the number of shares stands still. `staked` is the TAO at the
    validators, `idle` the TAO in the basket's account that is not staked (a
    sale is paid from it first, and a rebalance stakes it), and `locked` the
    part of the last harvests that the shares do not divide yet: it enters
    over one basket period. `cap` is the most TAO that the basket may hold
    after a purchase.

    `validators` lists each validator with its `weight` (the part of the
    basket's stake that should be there), its two caps (`max_share`, the
    largest part, and `max_stake`, the most TAO) and what is `staked` there
    now. `pending` is the list that root has set and that is not in force yet,
    with the block from which a rebalance puts it in force. `impaired` is true
    if the validators hold less than the hub left there: the basket takes no
    order until root lists the validators that hold the stake.

    Amounts are exact decimal strings in TAO. Weights and shares are fractions
    of one.
    """
    view = await view.at()
    rows = await view.query_map(st.Rails.Baskets)
    records = []
    for key, basket in rows:
        basket_id = int(key[0] if isinstance(key, (list, tuple)) else key)
        stakes = dict(
            (str(validator), int(stake))
            for validator, stake in await view.runtime(api.RailsApi.basket_stakes, [basket_id])
        )
        rate = await view.runtime(api.RailsApi.basket_rate, [basket_id])
        idle = await view.runtime(api.RailsApi.basket_idle, [basket_id])
        pending = await view.query(st.Rails.PendingBasketWeights, [basket_id])
        staked = sum(stakes.values())
        records.append(
            {
                "basket": basket_id,
                "name": utf8_text(basket["name"]),
                "symbol": utf8_text(basket["symbol"]),
                "rate": None if rate is None else int(rate) / _RATE_SCALE,
                "shares": tusd_from_units(basket["shares"]),
                "staked": tusd_from_units(staked),
                "idle": tusd_from_units(idle or 0),
                "locked": tusd_from_units(basket["locked"]),
                "cap": tusd_from_units(basket["cap"]),
                "rebalanced_at": int(basket["rebalanced_at"]),
                "impaired": staked < int(basket["booked"]),
                "validators": _constituents(basket["validators"], stakes),
                "pending": None
                if pending is None
                else {
                    "effective_at": int(pending["effective_at"]),
                    "validators": _constituents(pending["validators"], stakes),
                },
            }
        )
    return sorted(records, key=lambda record: record["basket"])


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
    price over time and the oracle's price.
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
