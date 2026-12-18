"""The flusher: it hands the hub's messages for one spoke to the transport, for as long as
it runs.

The hub keeps its messages in a queue for each bridge until someone asks the gateway to
hand them to the transport (`Gateway.flush`): the flusher does. A message that is not
paid for is deferred, so that the ones behind it leave. The flusher sends a deferred
message as soon as the hub pays all that the transport charges for it (`Gateway.send`).
It raises an alert when the gateway cannot hand over the message at the head of the
queue. When that message has been the head for long enough, the flusher defers it on the
hub, as anyone can, so that the messages behind it leave (`Rails.defer_outbound`). And it
has the hub send the portal its order limit when the portal is short of slots and no
message brings them, and pays for that message: the most that the hub pays the transport
for one (`Rails.grant_slots`).

Anyone may run a flusher. It has no power that another account lacks. It needs a key
that pays gas on the hub's EVM, and an account that pays the fees of the hub's calls.
"""

from __future__ import annotations

import asyncio
import time
from dataclasses import dataclass, field
from typing import Any

from eth_abi import decode as abi_decode
from eth_account import Account
from spoke import Spoke, calldata, send

import bittensor as bt
from bittensor import rails
from bittensor.evm.rpc import EvmRpc, EvmRpcError

# The Rails precompile on Bittensor's EVM.
RAILS_PRECOMPILE = "0x0000000000000000000000000000000000000815"
# How many of the messages in a spoke's line the gateway hands over in one call.
FLUSH_LIMIT = 8


@dataclass
class LimitWatch:
    """A limit of the hub that left the hub and has not reached the portal: which one,
    since when, and how long the flusher waits for it."""

    patience: float
    limit: int | None = None
    since: float = 0.0
    waits: float = 0.0

    def __post_init__(self) -> None:
        self.waits = self.patience

    def clear(self) -> None:
        self.limit, self.waits = None, self.patience


@dataclass
class Flusher:
    """One spoke's flusher.

    - `chain`, `hub`: the hub, as a chain of Bittensor and as its EVM.
    - `spoke`: the rails' contracts on the spoke.
    - `gateway`: the gateway's contract on the hub's EVM.
    - `bridge`: the id that the hub knows the spoke's portal by.
    - `evm_key`: the key that pays gas on the hub's EVM.
    - `wallet`: the account that signs the hub's calls.
    - `patience`: how many seconds the transport gets to carry the hub's order limit to
      the portal before the flusher has the hub send the limit again.
    - `every`: seconds between looks at the hub's messages for the spoke.
    - `give_up_after`: after this many looks in a row that failed, the flusher stops, so
      that what runs it can start it again with new connections. `None`: it never stops.
    """

    chain: bt.Client
    hub: EvmRpc
    spoke: Spoke
    gateway: str
    bridge: int
    evm_key: str
    wallet: Any
    patience: float
    every: float = 2.0
    give_up_after: int | None = None
    name: str = "keeper"
    # The deferred messages that this flusher has already said are not paid for.
    reported: set[int] = field(default_factory=set)
    # The message at the head of the queue that the gateway could not hand over.
    stuck: int | None = None

    def __post_init__(self) -> None:
        self.sender = Account.from_key(self.evm_key).address
        self.flush_call = rails.encode_flush(self.bridge, FLUSH_LIMIT)
        self.watch = LimitWatch(self.patience)

    def say(self, text: str) -> None:
        print(f"[{self.name}] {text}", flush=True)

    def head(self) -> int | None:
        """The number of the message at the head of the spoke's queue, if one waits there."""
        data = calldata("nextOutbound(uint32)", ["uint32"], [self.bridge])
        result = bytes.fromhex(self.hub.eth_call({"to": RAILS_PRECOMPILE, "data": data})[2:])
        pending, nonce = abi_decode(["bool", "uint64"], result[:64])
        return nonce if pending else None

    def refusal(self) -> str | None:
        """Why the gateway cannot take the spoke's queue now, or None if it can. A message
        that is not paid for is no reason: the gateway defers it. What stops a queue is a
        transport that refuses the message at its head, or a paused gateway."""
        try:
            self.hub.eth_call({"from": self.sender, "to": self.gateway, "data": self.flush_call})
        except EvmRpcError as error:
            return str(error)
        return None

    async def spoke_bridge(self) -> dict | None:
        """What the hub holds for the spoke: its messages, its account and its order
        slots. None before the hub knows the spoke's bridge."""
        for bridge in await self.chain.rails.bridges():
            if bridge["bridge"] == self.bridge:
                return bridge
        return None

    async def grant_slots(self, bridge: dict) -> None:
        """Has the hub send the portal its order limit alone, and pays for that message,
        when the portal holds at most half of its slots and no message brings them:

        - The portal has the hub's limit, the hub has taken every order that the portal
          sent, and the hub can add slots. It adds them only when it queues a message, and
          orders that need no payment on the spoke bring none.
        - A limit of the hub left the hub and has not reached the portal: its message is
          late, or the portal cannot carry it out. The flusher gives the transport some
          time, and twice as much each time that it has the same limit sent again.

        The limit is a total. A message that says it again gives the portal no slot twice."""
        watch = self.watch
        reserve = bridge["message_reserve"]
        if reserve is None or self.spoke.order_slots() * 2 > bridge["max_order_slots"]:
            watch.clear()
            return
        limit = bridge["order_limit"]
        if limit > self.spoke.order_limit():
            if watch.limit != limit:
                watch.clear()
                watch.limit, watch.since = limit, time.monotonic()
            # While a message with the limit waits in the hub, that is the message to
            # send. The transport's time starts when it leaves.
            if bridge["order_limit_waiting"] == limit:
                watch.since = time.monotonic()
                return
            if time.monotonic() - watch.since < watch.waits:
                return
            what = f"its order limit of {limit} again: the portal has not received it"
        else:
            watch.clear()
            # An order that is on its way has an answer, which brings a higher limit.
            if self.spoke.next_order() != bridge["next_order"]:
                return
            in_use = bridge["messages_waiting"] + bridge["order_slots"]
            # The flusher pays for the message. The account must cover one slot more.
            covered = bridge["message_budget"].rao >= reserve.rao * (in_use + 1)
            if bridge["order_slots"] >= bridge["max_order_slots"] or not covered:
                return
            what = "a higher order limit: the portal is short of slots"
        result = await self.chain.submit_call(
            bt.calls.Rails.grant_slots(bridge=self.bridge), self.wallet
        )
        if result.success:
            watch.since, watch.waits = time.monotonic(), 2 * watch.waits
            self.say(f"the hub sends the spoke {what}")
        else:
            self.say(f"the hub sent the spoke no order limit: {result.message}")

    async def defer_if_stale(self, nonce: int) -> None:
        """Defers message `nonce`, which the gateway cannot hand over, once it has been at
        the head of the spoke's queue for long enough. Anyone can: the hub asks for no key."""
        since = int(await self.chain.query(bt.storage.Rails.HeadSince, [self.bridge]) or 0)
        waited = await self.chain.block() - since
        if waited < int(await self.chain.constant(bt.constants.Rails.StaleAfter)):
            return
        call = bt.calls.Rails.defer_outbound(bridge=self.bridge, nonce=nonce)
        result = await self.chain.submit_call(call, self.wallet)
        if result.success:
            self.say(
                f"deferred message {nonce}: the gateway could not hand it over for {waited} "
                "blocks. The messages behind it go on, and it leaves when the gateway can "
                "send it."
            )

    def paid_for(self, nonce: int) -> bool:
        """Whether the hub now pays all that the transport charges for deferred message
        `nonce`. The flusher adds nothing of its own: it sends the message only then."""
        try:
            data = rails.encode_send(self.bridge, nonce)
            self.hub.eth_call({"from": self.sender, "to": self.gateway, "data": data})
        except EvmRpcError:
            return False
        return True

    async def look(self) -> None:
        """One look at the spoke's queue."""
        nonce = self.head()
        reason = None if nonce is None else self.refusal()
        if reason is not None:
            if self.stuck != nonce:
                self.say(
                    f"ALERT: the gateway cannot hand message {nonce} of the spoke to the "
                    f"transport: {reason}. The messages behind it wait. Repair the "
                    "transport. If the message stays at the head, this keeper defers it so "
                    "that the others leave, as anyone can: "
                    f"Rails.defer_outbound({self.bridge}, {nonce})."
                )
            self.stuck = nonce
            await self.defer_if_stale(nonce)
        elif nonce is not None:
            # Each message in the queue leaves, or is deferred if it is not paid for.
            await asyncio.to_thread(send, self.hub, self.evm_key, self.gateway, self.flush_call)
            self.say("flushed the spoke's queue")
            self.stuck = None
        bridge = await self.spoke_bridge()
        if bridge is None:
            return
        await self.grant_slots(bridge)
        waiting = bridge["messages_deferred"]
        self.reported &= set(waiting)
        for nonce in waiting:
            if self.paid_for(nonce):
                data = rails.encode_send(self.bridge, nonce)
                await asyncio.to_thread(send, self.hub, self.evm_key, self.gateway, data)
                self.say(f"sent deferred message {nonce}")
            elif nonce not in self.reported:
                self.reported.add(nonce)
                self.say(
                    f"message {nonce} is deferred: the gateway cannot send it now. If the "
                    "transport charges more for it than the hub pays: pay into the spoke's "
                    "account on the hub (Rails.fund_messages), raise the ceiling, or pay "
                    "the difference (Gateway.send)."
                )

    async def run(self) -> None:
        failures = 0
        while True:
            await asyncio.sleep(self.every)
            try:
                await self.look()
                failures = 0
            except Exception as error:
                self.say(f"the flush failed: {error!r}")
                failures += 1
                if self.give_up_after is not None and failures >= self.give_up_after:
                    raise
