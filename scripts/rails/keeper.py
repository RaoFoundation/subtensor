"""The rig's keepers, for as long as this runs.

1. The price feed. The chain accepts a TAO price for 300 blocks. On the fast runtime
   that is 75 seconds: without a feed gamma stops minting, and credits orders return as
   refunds.
2. The flusher. The hub keeps its messages in a queue for each bridge until someone asks
   the gateway to hand them to the transport (`Gateway.flush`): this keeper does. A
   message that is not paid for is deferred, so that the ones behind it leave. The keeper
   sends a deferred message as soon as the hub pays all that the transport charges for it
   (`Gateway.send`). It raises an alert when the gateway cannot hand over the message at
   the head of the queue. When that message has been the head for long enough, the keeper
   defers it on the hub, as anyone can, so that the messages behind it leave
   (`Rails.defer_outbound`). And it has the hub send the portal its order limit when the
   portal is short of slots and no message brings them, and pays for that message: the
   most that the hub pays the transport for one (`Rails.grant_slots`).
3. The validators. The rig's validators score their miner again every half minute, as
   real validators do, so that they stay active and the index hotkeys keep earning.

In production the first is the root-set oracle, anyone may run the second, and the third
is what validators do.
"""

from __future__ import annotations

import asyncio
import json
import time
from dataclasses import dataclass

from eth_abi import decode as abi_decode
from rig import (
    DEPLOYMENTS,
    HUB_RPC,
    KEEPER,
    KEEPER_KEY,
    LIMIT_PATIENCE,
    SPOKE_BRIDGE,
    TAO_PRICE,
    UNIT,
    VALIDATED,
    Spoke,
    calldata,
    client,
    keeper_wallet,
    load_json,
    oracle_wallet,
    score_miner,
    send,
)

import bittensor as bt
from bittensor import rails
from bittensor.evm.rpc import EvmRpc, EvmRpcError

# Seconds between feeds: well inside the 75 seconds a price lasts.
FEED_EVERY = 20
# Seconds between looks at the hub's messages for the spoke.
FLUSH_EVERY = 2
# Seconds between the validators' weights: well inside the two minutes they stay active.
SCORE_EVERY = 30
# The Rails precompile on Bittensor's EVM.
RAILS_PRECOMPILE = "0x0000000000000000000000000000000000000815"
# The gateway's hand-over of up to eight of the messages in the spoke's line.
FLUSH = rails.encode_flush(SPOKE_BRIDGE, 8)


async def feed() -> None:
    oracle = oracle_wallet()
    async with client() as chain:
        while True:
            result = await chain.submit_call(
                bt.calls.SubtensorModule.feed_tao_usd_price(price=TAO_PRICE * UNIT), oracle
            )
            if not result.success:
                print(f"[keeper] the price feed failed: {result.message}", flush=True)
            await asyncio.sleep(FEED_EVERY)


def head(hub: EvmRpc) -> int | None:
    """The number of the message at the head of the spoke's queue, if one waits there."""
    data = calldata("nextOutbound(uint32)", ["uint32"], [SPOKE_BRIDGE])
    result = bytes.fromhex(hub.eth_call({"to": RAILS_PRECOMPILE, "data": data})[2:])
    pending, nonce = abi_decode(["bool", "uint64"], result[:64])
    return nonce if pending else None


def refusal(hub: EvmRpc, gateway: str) -> str | None:
    """Why the gateway cannot take the spoke's queue now, or None if it can. A message
    that is not paid for is no reason: the gateway defers it. What stops a queue is a
    transport that refuses the message at its head, or a paused gateway."""
    try:
        hub.eth_call({"from": KEEPER, "to": gateway, "data": FLUSH})
    except EvmRpcError as error:
        return str(error)
    return None


async def spoke_bridge(chain: bt.Client) -> dict | None:
    """What the hub holds for the spoke: its messages, its account and its order slots.
    None before the hub knows the spoke's bridge."""
    for bridge in await chain.rails.bridges():
        if bridge["bridge"] == SPOKE_BRIDGE:
            return bridge
    return None


@dataclass
class LimitWatch:
    """A limit of the hub that left the hub and has not reached the portal: which one,
    since when, and how long the keeper waits for it."""

    limit: int | None = None
    since: float = 0.0
    patience: float = LIMIT_PATIENCE

    def clear(self) -> None:
        self.limit, self.patience = None, LIMIT_PATIENCE


async def grant_slots(chain: bt.Client, bridge: dict, spoke: Spoke, watch: LimitWatch) -> None:
    """Has the hub send the portal its order limit alone, and pays for that message, when
    the portal holds at most half of its slots and no message brings them:

    - The portal has the hub's limit, the hub has taken every order that the portal
      sent, and the hub can add slots. It adds them only when it queues a message, and
      orders that need no payment on the spoke bring none.
    - A limit of the hub left the hub and has not reached the portal: its message is
      late, or the portal cannot carry it out. The keeper gives the transport some time,
      and twice as much each time that it has the same limit sent again.

    The limit is a total. A message that says it again gives the portal no slot twice."""
    reserve = bridge["message_reserve"]
    if reserve is None or spoke.order_slots() * 2 > bridge["max_order_slots"]:
        watch.clear()
        return
    limit = bridge["order_limit"]
    if limit > spoke.order_limit():
        if watch.limit != limit:
            watch.clear()
            watch.limit, watch.since = limit, time.monotonic()
        # While a message with the limit waits in the hub, that is the message to send.
        # The transport's time starts when it leaves.
        if bridge["order_limit_waiting"] == limit:
            watch.since = time.monotonic()
            return
        if time.monotonic() - watch.since < watch.patience:
            return
        what = f"its order limit of {limit} again: the portal has not received it"
    else:
        watch.clear()
        # An order that is on its way has an answer, which brings a higher limit.
        if spoke.next_order() != bridge["next_order"]:
            return
        in_use = bridge["messages_waiting"] + bridge["order_slots"]
        # The keeper pays for the message. The account must cover one slot more.
        covered = bridge["message_budget"].rao >= reserve.rao * (in_use + 1)
        if bridge["order_slots"] >= bridge["max_order_slots"] or not covered:
            return
        what = "a higher order limit: the portal is short of slots"
    result = await chain.submit_call(
        bt.calls.Rails.grant_slots(bridge=SPOKE_BRIDGE), keeper_wallet()
    )
    if result.success:
        watch.since, watch.patience = time.monotonic(), 2 * watch.patience
        print(f"[keeper] the hub sends the spoke {what}", flush=True)
    else:
        print(f"[keeper] the hub sent the spoke no order limit: {result.message}", flush=True)


async def defer_if_stale(chain: bt.Client, nonce: int) -> None:
    """Defers message `nonce`, which the gateway cannot hand over, once it has been at the
    head of the spoke's queue for long enough. Anyone can: the hub asks for no key."""
    since = int(await chain.query(bt.storage.Rails.HeadSince, [SPOKE_BRIDGE]) or 0)
    waited = await chain.block() - since
    if waited < int(await chain.constant(bt.constants.Rails.StaleAfter)):
        return
    call = bt.calls.Rails.defer_outbound(bridge=SPOKE_BRIDGE, nonce=nonce)
    result = await chain.submit_call(call, keeper_wallet())
    if result.success:
        print(
            f"[keeper] deferred message {nonce}: the gateway could not hand it over for "
            f"{waited} blocks. The messages behind it go on, and it leaves when the gateway "
            "can send it.",
            flush=True,
        )


def paid_for(hub: EvmRpc, gateway: str, nonce: int) -> bool:
    """Whether the hub now pays all that the transport charges for deferred message
    `nonce`. This keeper adds nothing of its own: it sends the message only then."""
    try:
        hub.eth_call(
            {"from": KEEPER, "to": gateway, "data": rails.encode_send(SPOKE_BRIDGE, nonce)}
        )
    except EvmRpcError:
        return False
    return True


async def flush() -> None:
    hub = EvmRpc(HUB_RPC)
    deployment = DEPLOYMENTS / "hub.local.json"
    spoke_deployment = DEPLOYMENTS / "spoke.local.json"
    # The deferred messages this keeper has already said are not paid for.
    reported: set[int] = set()
    # The message at the head of the queue that the gateway could not hand over.
    stuck: int | None = None
    watch = LimitWatch()
    async with client() as chain:
        while True:
            await asyncio.sleep(FLUSH_EVERY)
            try:
                # The contracts are deployed after this keeper starts.
                if not deployment.exists() or not spoke_deployment.exists():
                    continue
                gateway = json.loads(deployment.read_text())["gateway"]
                nonce = head(hub)
                reason = None if nonce is None else refusal(hub, gateway)
                if reason is not None:
                    if stuck != nonce:
                        print(
                            f"[keeper] ALERT: the gateway cannot hand message {nonce} of the "
                            f"spoke to the transport: {reason}. The messages behind it "
                            "wait. Repair the transport. If the message stays at the head, "
                            "this keeper defers it so that the others leave, as anyone can: "
                            f"Rails.defer_outbound({SPOKE_BRIDGE}, {nonce}).",
                            flush=True,
                        )
                    stuck = nonce
                    await defer_if_stale(chain, nonce)
                elif nonce is not None:
                    # Each message in the queue leaves, or is deferred if it is not paid for.
                    await asyncio.to_thread(send, hub, KEEPER_KEY, gateway, FLUSH)
                    print("[keeper] flushed the spoke's queue", flush=True)
                    stuck = None
                bridge = await spoke_bridge(chain)
                if bridge is None:
                    continue
                await grant_slots(chain, bridge, Spoke(load_json(spoke_deployment)), watch)
                waiting = bridge["messages_deferred"]
                reported &= set(waiting)
                for nonce in waiting:
                    if paid_for(hub, gateway, nonce):
                        data = rails.encode_send(SPOKE_BRIDGE, nonce)
                        await asyncio.to_thread(send, hub, KEEPER_KEY, gateway, data)
                        print(f"[keeper] sent deferred message {nonce}", flush=True)
                    elif nonce not in reported:
                        reported.add(nonce)
                        print(
                            f"[keeper] message {nonce} is deferred: the gateway cannot send "
                            "it now. If the transport charges more for it than the hub pays: "
                            "pay into the spoke's account on the hub (Rails.fund_messages), "
                            "raise the ceiling, or pay the difference (Gateway.send).",
                            flush=True,
                        )
            except Exception as error:
                print(f"[keeper] the flush failed: {error!r}", flush=True)


async def score() -> None:
    async with client() as chain:
        while True:
            await asyncio.sleep(SCORE_EVERY)
            try:
                for subnet in json.loads(VALIDATED.read_text()) if VALIDATED.exists() else []:
                    await score_miner(chain, subnet["index"], subnet["netuid"], subnet["miner_uid"])
            except Exception as error:
                print(f"[keeper] the validators did not score: {error!r}", flush=True)


async def main() -> None:
    await asyncio.gather(feed(), flush(), score())


if __name__ == "__main__":
    asyncio.run(main())
