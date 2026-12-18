"""Rehearses the hub of the rails on a fork of a chain that has real state.

    hub_fork.py --endpoint ws://HOST:9944                      # the chain's own runtime
    hub_fork.py --endpoint ws://HOST:9944 --wasm RUNTIME.wasm  # the chain's state, this runtime

The rig (`just rails-up`) runs the rails end to end on a new chain. This script runs the
hub on the state of a chain that exists: real subnets, real validators, the staking
pallet's real funds. It finds what only that state shows, as what a claim on a large
validator costs.

The fork is chopsticks (`npx @acala-network/chopsticks`): it reads the chain's state
block by block as it needs it, and it writes nothing to the chain. The chain must be a
copy of mainnet on which the development account `//Alice` is root, as a test chain is.
It must run this branch's runtime, or the fork gets it with `--wasm`: the file that
`cargo build --release -p node-subtensor` leaves in
`target/release/wbuild/node-subtensor-runtime/`. A runtime with another `spec_version`
than the chain's runs its migrations in the fork's first block.

A development account stands in for the gateway, so no transport and no EVM take part.
Each order is what the gateway would hand to `Rails.execute`, and each answer of the hub
is taken from its queue as the gateway takes it (`Rails.ack_outbound`). The transport and
the contracts have their own tests: the rig, and `base_sepolia.py --fork`.

What it does, as root does at a launch and then as a payer does:

1. names a bridge of its own (31337), the gateway, the reserve, the order slots and the
   limits;
2. opens the pool at the chain's price with the first liquidity;
3. opens a market for two subnets (`--subnets`), and checks that each index hotkey has
   its children;
4. buys and sells canonical TAO and each subnet's alpha;
5. buys credits at a service of the second subnet, after the hour that the pool's
   average price needs;
6. sends orders that the hub must refund;
7. opens a basket of the eight validators with the most stake on root, buys it, harvests
   at each validator, sells it;
8. changes the basket's list twice, each time after the 48 hours that new weights wait:
   a validator leaves, and another takes its place;
9. checks the books.

The periods of the chain pass in one block each: the fork can make a block with a much
higher number.

A first run takes about two hours. The fork reads from the chain what each block needs,
and the epoch of a subnet needs much. With `--db FILE` the fork keeps what it read: a
second run from the same `--block` takes minutes.

It needs Node.js for `npx`, and the SDK's Python environment (`sdk/python`).
"""

from __future__ import annotations

import argparse
import asyncio
import json
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import websockets

import bittensor as bt
from bittensor.evm.addresses import pubkey_to_ss58
from bittensor.keyfiles import Keypair
from bittensor.result import chain_error_from_dispatch

CHOPSTICKS = "npx --yes @acala-network/chopsticks@1.6.5"
UNIT = 10**9

# A bridge of its own. The bridge of a real spoke stays as it is.
BRIDGE = 31337
CHAIN = {"Evm": 31337}
DOMAIN = 31337
PORTAL = "0x" + bytes(12).hex() + "a0" * 20
PAYER = "0x" + "b1" * 20
BASKET = 1

# The limits that every chain starts with on the hub (`ChainLimits::PHASE_ONE`), in
# dollars with 9 decimals. The first liquidity crosses in two deposits of 20,000 dollars,
# as on the rig, so one message and the chain's hour are wider here.
FIRST_LIMITS = {
    "escrow_cap": 50_000 * UNIT,
    "per_message": 2_000 * UNIT,
    "chain_hourly": 5_000 * UNIT,
    "netuid_hourly": 2_000 * UNIT,
    "min_deposit": 5 * UNIT,
    "basket_hourly": 2_000 * UNIT,
    "basket_cap": 25_000 * UNIT,
}
SEED_LIMITS = {**FIRST_LIMITS, "per_message": 20_000 * UNIT, "chain_hourly": 50_000 * UNIT}
POOL_TUSD = 40_000

# The weights of the basket's eight validators, in parts of a million.
WEIGHTS = [200_000, 150_000, 150_000, 100_000, 100_000, 100_000, 100_000, 100_000]

# The names that the SDK asks a node under, and chopsticks answers under another.
RPC_ALIASES = {"account_nextIndex": "system_accountNextIndex"}


def say(what: str, text: str = "") -> None:
    print(f"[fork] {what}{': ' if text else ''}{text}", flush=True)


def units(amount: int) -> str:
    return f"{amount / UNIT:,.6f}".rstrip("0").rstrip(".")


def wallet(cold: str) -> SimpleNamespace:
    """A wallet of development keys, as the SDK's tests use one."""
    return SimpleNamespace(
        coldkey=Keypair.create_from_uri(cold),
        coldkeypub=Keypair(ss58_address=Keypair.create_from_uri(cold).ss58_address),
        hotkey=Keypair.create_from_uri(cold + "//hot"),
    )


ALICE = wallet("//Alice")
GATEWAY = wallet("//Rails//Gateway")
USER = wallet("//Rails//User")


def sub_account(pallet_id: bytes, sub: bytes) -> str:
    """The keyless account a pallet derives for `sub` (`into_sub_account_truncating`)."""
    return pubkey_to_ss58((b"modl" + pallet_id + sub).ljust(32, b"\0")[:32])


def vault_account(netuid: int) -> str:
    return sub_account(b"bt/rails", b"vlt/" + netuid.to_bytes(2, "little"))


def basket_account(basket: int) -> str:
    return sub_account(b"bt/rails", b"bkt/" + basket.to_bytes(2, "little"))


def index_hotkey(netuid: int) -> str:
    return sub_account(b"subtensr", b"idx/" + netuid.to_bytes(2, "little"))


RESERVE = sub_account(b"bt/rails", b"tao/")


# ---------------------------------------------------------------- the fork


async def rpc(url: str, method: str, params: list, *, timeout: float = 3_600):
    """One call of the fork's own RPC."""
    async with websockets.connect(url, max_size=None) as socket:
        await socket.send(
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        )
        reply = json.loads(await asyncio.wait_for(socket.recv(), timeout))
    if "error" in reply:
        raise RuntimeError(f"{method}: {reply['error']}")
    return reply["result"]


async def pass_blocks(url: str, blocks: int) -> None:
    """Makes one block whose number is `blocks` above the head: the chain's periods pass
    without the work of every block between."""
    head = int((await rpc(url, "chain_getHeader", []))["number"], 16)
    await rpc(url, "dev_newBlock", [{"count": 1, "unsafeBlockHeight": head + blocks}])


async def serve_proxy(upstream: str, port: int):
    """A WebSocket server in front of the fork. It renames the methods that the SDK asks
    under another name, and gives the data of `state_call` its `0x`."""

    async def handle(client):
        async with websockets.connect(upstream, max_size=None) as fork:

            async def to_fork():
                async for raw in client:
                    message = json.loads(raw)
                    for request in message if isinstance(message, list) else [message]:
                        request["method"] = RPC_ALIASES.get(request["method"], request["method"])
                        params = request.get("params")
                        if (
                            request["method"] == "state_call"
                            and isinstance(params, list)
                            and len(params) > 1
                            and not str(params[1]).startswith("0x")
                        ):
                            params[1] = "0x" + params[1]
                    await fork.send(json.dumps(message))

            async def to_client():
                async for raw in fork:
                    await client.send(raw)

            tasks = [asyncio.create_task(to_fork()), asyncio.create_task(to_client())]
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in tasks:
                task.cancel()

    return await websockets.serve(handle, "127.0.0.1", port, max_size=None)


def start_fork(args: argparse.Namespace) -> subprocess.Popen:
    command = [
        *args.chopsticks.split(),
        "--endpoint",
        args.endpoint,
        "--port",
        str(args.port),
        "--build-block-mode",
        "Instant",
        "--allow-unresolved-imports",
    ]
    if args.wasm:
        command += ["--wasm-override", str(args.wasm)]
    if args.block:
        command += ["--block", args.block]
    if args.db:
        command += ["--db", str(args.db)]
    return subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


async def wait_for_fork(url: str, fork: subprocess.Popen) -> None:
    deadline = time.monotonic() + 300
    while True:
        if fork.poll() is not None:
            raise SystemExit("chopsticks stopped: is the endpoint right, and is npx installed?")
        try:
            await rpc(url, "chain_getHeader", [], timeout=10)
            return
        except (OSError, asyncio.TimeoutError, websockets.WebSocketException):
            if time.monotonic() > deadline:
                raise SystemExit("the fork did not answer in five minutes") from None
            await asyncio.sleep(2)


# ---------------------------------------------------------------- the hub


class Hub:
    """The calls that the rehearsal makes on the fork."""

    def __init__(self, chain: bt.Client, fork_url: str):
        self.chain = chain
        self.fork_url = fork_url

    async def submit(self, call, who=ALICE, *, root: bool = False, expect: bool = True):
        if root:
            call = bt.calls.Sudo.sudo(call=await self.chain.compose(call))
        result = await self.chain.submit_call(call, who)
        if expect and not result.success:
            raise RuntimeError(f"{call}: {result.message}")
        if root and expect:
            # A call through sudo succeeds as an extrinsic when its inner call fails.
            for outcome in self.events(result, "Sudo", "Sudid"):
                if "Err" in outcome["sudo_result"]:
                    raise RuntimeError(f"{call}: {outcome['sudo_result']}")
        return result

    async def batch(self, calls: list, who=ALICE, *, root: bool = False):
        """Several calls in one extrinsic, and so in one block. All or none."""
        composed = [await self.chain.compose(call) for call in calls]
        return await self.submit(bt.calls.Utility.batch_all(calls=composed), who, root=root)

    async def query(self, item, keys=()):
        return await self.chain.query(item, list(keys))

    async def block(self) -> int:
        return int(await self.query(bt.storage.System.Number))

    async def now(self) -> int:
        """The chain's clock, in seconds."""
        return int(await self.query(bt.storage.Timestamp.Now)) // 1_000

    async def free(self, account: str) -> int:
        return int((await self.query(bt.storage.System.Account, [account]))["data"]["free"])

    async def drain(self) -> list[dict]:
        """Takes every queued answer out of the hub in one extrinsic, as the gateway does
        when it hands the messages to the transport. Returns the messages."""
        head = int(await self.query(bt.storage.Rails.NextOutbound, [BRIDGE]) or 0)
        end = int(await self.query(bt.storage.Rails.NextMessage, [BRIDGE]) or 0)
        taken, calls = [], []
        for nonce in range(head, end):
            message = await self.query(bt.storage.Rails.Outbox, [BRIDGE, nonce])
            if message is not None:
                taken.append(message)
                calls.append(bt.calls.Rails.ack_outbound(bridge=BRIDGE, nonce=nonce, paid=0))
        if calls:
            await self.batch(calls, GATEWAY)
        return taken

    async def orders(self, orders: list[tuple]) -> tuple[list[dict], object]:
        """Delivers orders as the gateway, in one extrinsic. An order is its source, its
        amount, its destination, its least and its deadline (`None`: in an hour).
        Returns what became of each, and the result of the extrinsic."""
        first = int(await self.query(bt.storage.Rails.NextOrder, [BRIDGE]) or 0)
        in_an_hour = await self.now() + 3_600
        calls = [
            bt.calls.Rails.execute(
                domain=DOMAIN,
                sender=PORTAL,
                order={
                    "nonce": first + place,
                    "payer": PAYER,
                    "source": source,
                    "amount": amount,
                    "destination": destination,
                    "min_out": min_out,
                    "deadline": in_an_hour if deadline is None else deadline,
                },
            )
            for place, (source, amount, destination, min_out, deadline) in enumerate(orders)
        ]
        if len(calls) == 1:
            result = await self.submit(calls[0], GATEWAY)
        else:
            result = await self.batch(calls, GATEWAY)
        outcomes = [
            (await self.query(bt.storage.Rails.Receipts, [BRIDGE, first + place]))["outcome"]
            for place in range(len(orders))
        ]
        return outcomes, result

    async def order(self, source, amount: int, destination: dict, *, min_out: int = 0):
        """Delivers one order. Returns what became of it, and the result."""
        outcomes, result = await self.orders([(source, amount, destination, min_out, None)])
        return outcomes[0], result

    def events(self, result, module: str, name: str) -> list[dict]:
        return [
            event["attributes"]
            for event in result.events
            if event["module_id"] == module and event["event_id"] == name
        ]

    def charged(self, result) -> float:
        """The execution time that the extrinsic was charged, in milliseconds."""
        for name in ("ExtrinsicSuccess", "ExtrinsicFailed"):
            for event in self.events(result, "System", name):
                return int(event["dispatch_info"]["weight"]["ref_time"]) / 10**9
        return 0.0

    async def declared(self, call, who) -> float:
        """The execution time that `call` declares, in milliseconds."""
        weight = await self.chain.estimate_weight(
            await self.chain.compose(call), address=who.coldkey.ss58_address
        )
        return int(weight["ref_time"]) / 10**9


def settled(outcome: dict) -> int:
    assert "Settled" in outcome, f"the hub did not settle the order: {outcome}"
    return int(outcome["Settled"]["amount_out"])


def refunded(outcome: dict) -> str:
    """The name of the error that a refunded order has in its receipt."""
    assert "Refunded" in outcome, f"the hub did not refund the order: {outcome}"
    error = chain_error_from_dispatch(outcome["Refunded"]["error"])
    return error.name or error.message


# ---------------------------------------------------------------- the steps


async def set_up(hub: Hub) -> None:
    root = await hub.query(bt.storage.Sudo.Key)
    assert root == ALICE.coldkey.ss58_address, (
        f"root of this chain is {root}: the rehearsal needs a chain whose root is //Alice"
    )
    assert await hub.query(bt.storage.Rails.Gateway) is None, "the chain has a gateway already"
    await hub.batch(
        [
            bt.calls.Balances.transfer_keep_alive(dest=who.coldkey.ss58_address, value=1_000 * UNIT)
            for who in (GATEWAY, USER)
        ]
    )
    await hub.batch(
        [
            bt.calls.Tusd.set_bridge(
                id=BRIDGE,
                route={"origin": CHAIN, "domain": DOMAIN, "portal": PORTAL, "asset": "Usdc"},
                mint_cap=10_000_000 * UNIT,
                window_limit=5_000_000 * UNIT,
                window_period=100,
            ),
            bt.calls.Tusd.set_bridge_enabled(id=BRIDGE, enabled=True),
            bt.calls.Rails.set_gateway(gateway=GATEWAY.coldkey.ss58_address),
            bt.calls.Rails.set_message_reserve(bridge=BRIDGE, reserve=1_000_000, ceiling=2_000_000),
        ],
        root=True,
    )
    await hub.submit(bt.calls.Rails.fund_messages(bridge=BRIDGE, amount=UNIT))
    await hub.batch(
        [
            bt.calls.Rails.set_max_order_slots(bridge=BRIDGE, max=16),
            bt.calls.Rails.set_bridge_limits(chain=CHAIN, limits=SEED_LIMITS),
        ],
        root=True,
    )
    await hub.drain()
    price = await hub.query(bt.storage.SubtensorModule.TaoUsdPrice)
    say(
        "set up",
        f"spec {await hub.chain.spec_version()}, block {await hub.block()}. A stand-in "
        f"gateway and bridge {BRIDGE}. The chain's price is {units(int(price['accepted']))} "
        f"dollars for a TAO, fed at block {price['fed_at']}",
    )


async def open_pool(hub: Hub) -> None:
    """The first liquidity: USDC becomes tUSD at the provider's account, and goes into the
    pool with TAO at the chain's price."""
    alice = ALICE.coldkey.ss58_address
    await hub.submit(bt.calls.CanonicalPool.set_enabled(enabled=True), root=True)
    half = POOL_TUSD // 2 * UNIT
    outcomes, _ = await hub.orders([("Stable", half, {"NativeTusd": {"to": alice}}, 0, None)] * 2)
    assert [settled(outcome) for outcome in outcomes] == [half, half]
    price = int((await hub.query(bt.storage.SubtensorModule.TaoUsdPrice))["accepted"])
    await hub.submit(
        bt.calls.CanonicalPool.add_liquidity(
            max_tao=POOL_TUSD * UNIT * UNIT // price, max_tusd=POOL_TUSD * UNIT, min_shares=0
        )
    )
    await hub.drain()
    say(
        "the pool",
        f"{units(int(await hub.query(bt.storage.CanonicalPool.ReserveTao)))} TAO and "
        f"{units(int(await hub.query(bt.storage.CanonicalPool.ReserveTusd)))} tUSD",
    )


async def open_markets(hub: Hub, subnets: list[int]) -> None:
    await hub.batch(
        [
            bt.calls.Rails.register_token(bridge=BRIDGE, asset="Tao", address="0x" + "c1" * 20),
            bt.calls.Rails.set_tao_cap(bridge=BRIDGE, cap=100_000 * UNIT),
        ],
        root=True,
    )
    for netuid in subnets:
        result = await hub.submit(
            bt.calls.Rails.open_market(netuid=netuid, cap=1_000_000 * UNIT), root=True
        )
        children = await hub.query(
            bt.storage.SubtensorModule.ChildKeys, [index_hotkey(netuid), netuid]
        )
        assert children, f"the index hotkey of subnet {netuid} has no children"
        say(
            f"opened the market of subnet {netuid}",
            f"charged {hub.charged(result):.2f} ms. The index hotkey has {len(children)} "
            f"children, each with {int(children[0][0]) / 2**64:.1%} of its stake weight",
        )
        token = "0x" + bytes([0xD0, netuid % 256]).hex() * 10
        await hub.submit(
            bt.calls.Rails.list_market(netuid=netuid, bridge=BRIDGE, address=token), root=True
        )
    await hub.drain()


async def trade_tao(hub: Hub) -> None:
    before = await hub.free(RESERVE)
    outcome, _ = await hub.order("Stable", 200 * UNIT, {"Tao": {"to": PAYER}})
    bought = settled(outcome)
    assert await hub.free(RESERVE) - before == bought
    outcome, _ = await hub.order("Tao", bought // 2, {"Stable": {"to": PAYER}})
    back = settled(outcome)
    assert back > 99 * UNIT, "more than 1% was lost on the way back"
    say(
        "TAO",
        f"200 USDC -> {units(bought)} TAO in the reserve; {units(bought // 2)} TAO -> "
        f"{units(back)} USDC",
    )


async def trade_alpha(hub: Hub, netuid: int) -> None:
    vault, index = vault_account(netuid), index_hotkey(netuid)
    outcome, bought = await hub.order(
        "Stable", 100 * UNIT, {"Alpha": {"netuid": netuid, "to": PAYER}}
    )
    shares = settled(outcome)
    stake = await hub.chain.staking.stake(vault, index, netuid)
    listed = await hub.query(bt.storage.SubtensorModule.StakingHotkeys, [vault])
    assert int(await hub.query(bt.storage.Rails.AlphaSupply, [netuid, BRIDGE])) == shares
    assert listed == [index], f"the vault stakes at {listed}"
    outcome, sold = await hub.order({"Alpha": netuid}, shares, {"Stable": {"to": PAYER}})
    back = settled(outcome)
    assert back > 95 * UNIT, "more than 5% was lost in a round trip"
    say(
        f"the alpha of subnet {netuid}",
        f"100 USDC -> {units(shares)} shares, {stake} staked through the index hotkey "
        f"(charged {hub.charged(bought):.2f} ms); all sold -> {units(back)} USDC "
        f"(charged {hub.charged(sold):.2f} ms)",
    )


async def buy_credits(hub: Hub, netuid: int) -> None:
    """A deposit becomes credit at a service of a real subnet, in one step."""
    storage = bt.storage.SubtensorModule
    # The pool values credits by its price over time, and has none in its first hour.
    await pass_blocks(
        hub.fork_url, int(await hub.chain.constant(bt.constants.CanonicalPool.TwapPeriod)) + 1
    )
    owner = await hub.query(storage.SubnetOwner, [netuid])
    service = await hub.query(storage.SubnetOwnerHotkey, [netuid])
    enable = bt.calls.AdminUtils.sudo_set_subnet_gamma_enabled(netuid=netuid, enabled=True)
    for _ in range(40):
        if await hub.query(storage.SubnetGammaEnabled, [netuid]):
            break
        # The chain takes no admin call for a subnet in the blocks before its epoch.
        await hub.submit(enable, root=True, expect=False)
    assert await hub.query(storage.SubnetGammaEnabled, [netuid]), "gamma is not enabled"
    if not await hub.query(storage.Services, [netuid, service]):
        # The subnet's owner names the service. Root signs as the owner here.
        call = bt.calls.SubtensorModule.set_service(
            netuid=netuid, hotkey=service, url="https://service.example"
        )
        await hub.submit(bt.calls.Sudo.sudo_as(who=owner, call=await hub.chain.compose(call)))
    payer = {"Evm": {"chain_id": CHAIN["Evm"], "address": PAYER}}
    spent = storage.GammaSpentByPayer
    before = int(await hub.query(spent, [netuid, service, payer]) or 0)
    outcome, result = await hub.order(
        "Stable",
        50 * UNIT,
        {"Credits": {"netuid": netuid, "service": service, "beneficiary": PAYER}},
    )
    gamma = settled(outcome)
    assert int(await hub.query(spent, [netuid, service, payer]) or 0) - before == gamma > 0
    # A spend through a bridge has the new event only.
    assert len(hub.events(result, "SubtensorModule", "GammaSpentV2")) == 1
    assert not hub.events(result, "SubtensorModule", "GammaSpent")
    say(
        f"credits at a service of subnet {netuid}",
        f"50 USDC -> {units(gamma)} gamma burned for evm:{CHAIN['Evm']}:{PAYER[:6]}…, in "
        f"one step (charged {hub.charged(result):.2f} ms)",
    )


async def refunds(hub: Hub, netuid: int) -> None:
    orders = [
        ("Stable", 25 * UNIT, {"Alpha": {"netuid": netuid, "to": PAYER}}, 10**15, None),
        ("Stable", 25 * UNIT, {"Tao": {"to": PAYER}}, 0, await hub.now() - 1),
        ("Stable", 3 * UNIT, {"Tao": {"to": PAYER}}, 0, None),
        ("Stable", 30_000 * UNIT, {"Tao": {"to": PAYER}}, 0, None),
    ]
    outcomes, _ = await hub.orders(orders)
    names = [refunded(outcome) for outcome in outcomes]
    answers = await hub.drain()
    returned = [
        answer["Credit"] for answer in answers if "Credit" in answer and answer["Credit"]["refund"]
    ]
    assert [credit["amount"] for credit in returned] == [order[1] for order in orders], answers
    say(
        "refunds, each in full",
        f"below its minimum: {names[0]}; after its deadline: {names[1]}; under the least "
        f"deposit: {names[2]}; over the chain's limits: {names[3]}",
    )


async def root_validators(hub: Hub, count: int) -> list[str]:
    """The `count` validators of the root network with the most stake there."""
    storage = bt.storage.SubtensorModule
    found = []
    for uid in range(int(await hub.query(storage.SubnetworkN, [0]))):
        hotkey = await hub.query(storage.Keys, [0, uid])
        found.append((int(await hub.query(storage.TotalHotkeyAlpha, [hotkey, 0]) or 0), hotkey))
    found.sort(reverse=True)
    return [hotkey for _, hotkey in found[:count]]


def constituents(validators: list[str], weights: list[int]) -> list[dict]:
    return [
        {
            "validator": hotkey,
            "weight": weight,
            "max_share": min(1_000_000, weight + 300_000),
            "max_stake": 10_000 * UNIT,
        }
        for hotkey, weight in zip(validators, weights)
    ]


async def basket_state(hub: Hub) -> str:
    api = bt.runtime_api.RailsApi
    stakes = await hub.chain.runtime(api.basket_stakes, [BASKET])
    listed = await hub.query(bt.storage.SubtensorModule.StakingHotkeys, [basket_account(BASKET)])
    return (
        ", ".join(f"{hotkey[:6]}… {units(int(stake))}" for hotkey, stake in stakes)
        + f" TAO; its account stakes at {len(listed or [])} hotkeys"
    )


async def basket(hub: Hub) -> None:
    api = bt.runtime_api.RailsApi
    validators = await root_validators(hub, 9)
    listed, ninth = validators[:8], validators[8]
    await hub.batch(
        [
            bt.calls.Rails.open_basket(
                basket=BASKET,
                name="Bittensor Validator Basket",
                symbol="BETA",
                cap=10_000 * UNIT,
                validators=constituents(listed, WEIGHTS),
            ),
            bt.calls.Rails.list_basket(basket=BASKET, bridge=BRIDGE, address="0x" + "be" * 20),
        ],
        root=True,
    )
    # The pool takes at most a part of its reserve in one swap: this stays under it.
    outcome, bought = await hub.order(
        "Stable", 700 * UNIT, {"Basket": {"basket": BASKET, "to": PAYER}}
    )
    shares = settled(outcome)
    say(
        "bought a basket of the eight largest validators of root",
        f"700 USDC -> {units(shares)} shares (charged {hub.charged(bought):.2f} ms): "
        + await basket_state(hub),
    )

    # Anyone harvests. So soon after the purchase a claim brings nothing: this shows
    # what the claim of the staking pallet costs at a large validator.
    fund = bt.runtime_api.BetaBasketRuntimeApi.get_validator_basket
    for hotkey in listed:
        call = bt.calls.Rails.harvest_basket(basket=BASKET, validator=hotkey)
        declared = await hub.declared(call, USER)
        result = await hub.submit(call, USER, expect=False)
        too_small = result.error is not None and result.error.name == "HarvestTooSmall"
        assert result.success or too_small, result.message
        brought = [int(event["tao"]) for event in hub.events(result, "Rails", "BasketHarvested")]
        say(
            f"a harvest at {hotkey[:6]}…",
            f"{'brought ' + units(sum(brought)) + ' TAO' if result.success else 'too small'}; "
            f"the validator's fund has {len(await hub.chain.runtime(fund, [hotkey]))} "
            f"positions; declared {declared:.0f} ms, charged {hub.charged(result):.0f} ms, "
            f"fee {result.fee}",
        )

    outcome, sold = await hub.order({"Basket": BASKET}, shares // 2, {"Stable": {"to": PAYER}})
    back = settled(outcome)
    outcomes, _ = await hub.orders(
        [
            ({"Basket": BASKET}, shares // 4, {"Tao": {"to": PAYER}}, 0, None),
            ({"Basket": BASKET}, shares // 8, {"Stable": {"to": PAYER}}, 10**15, None),
        ]
    )
    for_tao = settled(outcomes[0])
    # Root has no pool: a share is worth the TAO that was staked for it, and what the
    # stake earned since.
    assert 0 <= for_tao - shares // 4 <= shares // 4_000, (for_tao, shares)
    say(
        "sold the basket",
        f"half -> {units(back)} USDC (charged {hub.charged(sold):.2f} ms); a quarter -> "
        f"{units(for_tao)} canonical TAO; a sale below its minimum: "
        f"{refunded(outcomes[1])}",
    )
    await hub.drain()

    # A validator leaves the basket: weight zero, 48 hours, a rebalance.
    delay = int(await hub.chain.constant(bt.constants.Rails.BasketWeightDelay))
    leaving = [300_000, *WEIGHTS[1:7], 0]
    await hub.submit(
        bt.calls.Rails.set_basket_weights(basket=BASKET, validators=constituents(listed, leaving)),
        root=True,
    )
    await rebalance(hub, delay, "the eighth validator left")
    stakes = dict(await hub.chain.runtime(api.basket_stakes, [BASKET]))
    assert not int(stakes.get(listed[7], 0)), "the validator that left still holds stake"

    # Another takes its place: a list that leaves out the validator that holds nothing.
    await hub.submit(
        bt.calls.Rails.set_basket_weights(
            basket=BASKET, validators=constituents([*listed[:7], ninth], WEIGHTS)
        ),
        root=True,
    )
    await rebalance(hub, delay, "the ninth validator of root took its place")
    stakes = dict(await hub.chain.runtime(api.basket_stakes, [BASKET]))
    assert int(stakes.get(ninth, 0)), "the new validator holds no stake"


async def rebalance(hub: Hub, delay: int, what: str) -> None:
    await pass_blocks(hub.fork_url, delay + 1)
    call = bt.calls.Rails.rebalance_basket(basket=BASKET)
    declared = await hub.declared(call, USER)
    result = await hub.submit(call, USER)
    moved = hub.events(result, "Rails", "BasketRebalanced")[0]["moved"]
    say(
        f"a rebalance after {delay} blocks: {what}",
        f"moved {units(int(moved))} TAO; declared {declared:.0f} ms, charged "
        f"{hub.charged(result):.0f} ms, fee {result.fee}. " + await basket_state(hub),
    )


async def books(hub: Hub) -> None:
    storage = bt.storage
    issuance = int(await hub.query(storage.Tusd.TotalIssuance))
    outstanding = int(await hub.query(storage.Tusd.BridgeOutstanding, [BRIDGE]) or 0)
    supply = int(await hub.query(storage.Rails.TaoSupply, [BRIDGE]) or 0)
    reserve = await hub.free(RESERVE)
    escrow = int(await hub.chain.runtime(bt.runtime_api.RailsApi.chain_escrow, [CHAIN]))
    assert issuance == outstanding == escrow, (issuance, outstanding, escrow)
    assert reserve >= supply, (reserve, supply)
    say(
        "the books hold",
        f"{units(issuance)} tUSD exist, all from this bridge, and the hub counts as much "
        f"in escrow; {units(supply)} canonical TAO for {units(reserve)} TAO in the reserve",
    )


async def rehearse(args: argparse.Namespace) -> None:
    fork_url = f"ws://127.0.0.1:{args.port}"
    fork = start_fork(args)
    try:
        await wait_for_fork(fork_url, fork)
        proxy = await serve_proxy(fork_url, args.port + 1)
        chain = bt.Client(
            f"ws://127.0.0.1:{args.port + 1}", fallback_endpoints=[], archive_endpoints=[]
        )
        async with chain:
            hub = Hub(chain, fork_url)
            first, second = args.subnets
            await set_up(hub)
            await open_pool(hub)
            await open_markets(hub, [first, second])
            await trade_tao(hub)
            await trade_alpha(hub, first)
            await trade_alpha(hub, second)
            await buy_credits(hub, second)
            await refunds(hub, first)
            await basket(hub)
            await books(hub)
        proxy.close()
        say("passed")
    finally:
        fork.terminate()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--endpoint", required=True, help="The chain to fork (ws:// or wss://).")
    parser.add_argument("--wasm", type=Path, help="The runtime to run on the fork.")
    parser.add_argument(
        "--block", help="The block to fork at: a number or a hash. Default: the head."
    )
    parser.add_argument("--db", type=Path, help="Where the fork keeps the state that it read.")
    parser.add_argument(
        "--port", type=int, default=9955, help="The fork's port. The next one is used too."
    )
    parser.add_argument(
        "--subnets",
        type=int,
        nargs=2,
        default=[64, 51],
        metavar="NETUID",
        help="The two subnets that get a market. The second also sells credits.",
    )
    parser.add_argument(
        "--chopsticks",
        default=CHOPSTICKS,
        help="The command that starts chopsticks. With --db it needs its SQLite module: "
        "install the package in a directory, and name its binary here.",
    )
    args = parser.parse_args()
    if args.wasm and not args.wasm.is_file():
        sys.exit(f"no runtime at {args.wasm}")
    asyncio.run(rehearse(args))


if __name__ == "__main__":
    main()
