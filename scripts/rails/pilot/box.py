"""The pilot on the machine that runs its services, next to the hub's node.

    pilot.sh keys                    # makes the keys of the pilot's accounts
    pilot.sh hub                     # the hub's side: the transport and the gateway
    pilot.sh services BASE.json      # writes what the services read
    pilot.sh connect                 # root's calls that connect the hub to Base
    pilot.sh pool                    # puts the first liquidity into the pool
    pilot.sh status                  # what is deployed, and what each account holds
    pilot.sh pause                   # the guardian stops the portal on Base, at once
    pilot.sh resume --schedule       # the owners ask the timelock to resume it
    pilot.sh resume --execute        # 48 hours later: the timelock resumes it
    pilot.sh redeem ADDRESS DOLLARS  # root's account turns tUSD into USDC for ADDRESS

The keys are made here, each in a file that only this user can read, under
`~/rails-pilot/keys` (or $PILOT_HOME). They never leave this machine, and nothing writes
them into the repository. `keys` and `hub` write `box.json`: the addresses, and no key.
That file goes to the machine that deploys the side of Base (`base.py`), and that
machine's `base.json` comes back here for `services`.

Root on the hub is the account of `[hub] sudo` in pilot.toml: on a copy of Bittensor
that is a development key that everyone knows. It signs `hub`, `connect`, `pool` and
`redeem`.

`pilot.sh` runs this script in the SDK's Python environment.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import time
from pathlib import Path

from common import (
    DOLLAR,
    ETHER,
    HOME,
    KEYS,
    ZERO,
    Chain,
    account,
    calldata,
    chain_metadata,
    client,
    deploy_transport,
    die,
    forge_script,
    hand_over,
    install_contracts,
    keeper_wallet,
    load,
    mirror,
    need,
    new_key,
    open_spoke,
    private_directory,
    save,
    say,
    settings,
    wallet,
    write_private,
)
from eth_utils import keccak, to_checksum_address
from spoke import Spoke

import bittensor as bt
from bittensor.evm.addresses import ss58_to_pubkey
from bittensor.keyfiles import Keypair

UNIT = 10**9
BOX = HOME / "box.json"
BASE = HOME / "base.json"
AGENTS = HOME / "agents"
# What the Safe signs for one call, and how it takes the call with the signatures.
SAFE_CALL = ["address", "uint256", "bytes", "uint8", "uint256", "uint256", "uint256", "address",
             "address"]  # fmt: skip
SAFE_HASH = (
    "getTransactionHash(address,uint256,bytes,uint8,uint256,uint256,uint256,address,address,"
    "uint256)"
)
SAFE_EXECUTE = (
    "execTransaction(address,uint256,bytes,uint8,uint256,uint256,uint256,address,address,bytes)"
)
TIMELOCK_CALL = ["address", "uint256", "bytes", "bytes32", "bytes32"]


def account_names(cfg: dict) -> dict:
    pilot = cfg["pilot"]
    return {
        "signers": [f"signer-{number}" for number in range(1, pilot["signers"] + 1)],
        "owners": [f"owner-{number}" for number in range(1, pilot["owners"] + 1)],
        "single": ["relayer", "keeper", "guardian", "hub-deployer", "hub-admin"],
    }


class Hub:
    """The hub, and root's account on it."""

    def __init__(self, chain: bt.Client, cfg: dict):
        self.chain = chain
        self.root = wallet(Keypair.create_from_uri(cfg["hub"]["sudo"]))

    async def check_root(self) -> None:
        key = await self.query(bt.storage.Sudo.Key)
        if key != self.root.coldkey.ss58_address:
            die(f"root of this chain is {key}, not the account of `[hub] sudo` in pilot.toml")

    async def query(self, item, keys=()):
        return await self.chain.query(item, list(keys))

    async def submit(self, call, who=None, *, root: bool = False):
        """Submits `call`, through sudo if `root`, and stops if the chain refuses it."""
        if root:
            call = bt.calls.Sudo.sudo(call=await self.chain.compose(call))
        result = await self.chain.submit_call(call, who or self.root)
        if not result.success:
            die(f"the hub refused {call}: {result.message}")
        # A call through sudo succeeds as an extrinsic when its inner call fails.
        for event in result.events:
            sudid = (event["module_id"], event["event_id"]) == ("Sudo", "Sudid")
            if sudid and "Err" in event["attributes"]["sudo_result"]:
                die(f"the hub refused {call}: {event['attributes']['sudo_result']}")
        return result

    async def batch(self, calls: list, *, root: bool = False):
        """Several calls in one extrinsic. All or none."""
        composed = [await self.chain.compose(call) for call in calls]
        return await self.submit(bt.calls.Utility.batch_all(calls=composed), root=root)

    async def free(self, who: str) -> int:
        return int((await self.query(bt.storage.System.Account, [who]))["data"]["free"])


async def wait_for(what: str, check, *, timeout: float = 900, every: float = 6.0):
    """Waits until `check` returns something true, and returns it."""
    deadline = time.monotonic() + timeout
    said = False
    while True:
        value = await check()
        if value:
            return value
        if not said:
            say(f"waiting for {what}")
            said = True
        if time.monotonic() > deadline:
            die(f"timed out waiting for {what}. The services must run: `pilot.sh up`")
        await asyncio.sleep(every)


# ---------------------------------------------------------------- keys


def keys(cfg: dict) -> None:
    names = account_names(cfg)
    private_directory(HOME)
    private_directory(KEYS)
    made = [name for group in names.values() for name in group if new_key(name)]
    box = load(BOX) if BOX.exists() else {}
    box["accounts"] = {
        "signers": [account(name).address for name in names["signers"]],
        "owners": [account(name).address for name in names["owners"]],
        "relayer": account("relayer").address,
        "keeper": account("keeper").address,
        "guardian": account("guardian").address,
        "hubDeployer": account("hub-deployer").address,
        "hubAdmin": account("hub-admin").address,
    }
    save(BOX, box)
    say(f"made {len(made)} keys in {KEYS}" if made else f"the keys in {KEYS} exist already")
    for name, value in box["accounts"].items():
        say(f"  {name}: {', '.join(value) if isinstance(value, list) else value}")
    say(f"wrote {BOX}: the addresses, and no key")


# ---------------------------------------------------------------- the hub's side


async def fund(hub: Hub, cfg: dict, box: dict) -> None:
    """Root's account gives the accounts that pay on the hub their TAO."""
    coin, accounts = cfg["hub"]["coin"], box["accounts"]
    wanted = {
        mirror(accounts["hubDeployer"]): coin["deployer"],
        mirror(accounts["hubAdmin"]): coin["admin"],
        mirror(accounts["guardian"]): coin["guardian"],
        mirror(accounts["relayer"]): coin["relayer"],
        # The keeper pays gas on the hub's EVM, and the fees of the hub's calls.
        mirror(accounts["keeper"]): coin["keeper"],
        keeper_wallet().coldkey.ss58_address: coin["keeper"],
    }
    wanted.update({mirror(signer): coin["signer"] for signer in accounts["signers"]})
    calls = []
    for who, amount in wanted.items():
        held = await hub.free(who)
        if held < amount:
            calls.append(bt.calls.Balances.transfer_keep_alive(dest=who, value=amount - held))
    if calls:
        await hub.batch(calls)
    say(f"root's account gave {len(calls)} of the pilot's {len(wanted)} accounts their TAO")


async def hub_side(cfg: dict, fresh: bool) -> None:
    need("forge", "npm")
    install_contracts()
    if not BOX.exists():
        die("make the keys first: `pilot.sh keys`")
    box, network, pilot = load(BOX), cfg["hub"], cfg["pilot"]
    evm = Chain(network["rpc"])
    if evm.rpc.chain_id() != network["chain_id"]:
        die(f"the EVM at {network['rpc']} is not chain {network['chain_id']}")
    progress = HOME / "hub.state.json"
    state = {} if fresh or not progress.exists() else load(progress)

    async with client(cfg["hub"]["ws"]) as chain:
        hub = Hub(chain, cfg)
        await hub.check_root()
        if not await hub.query(bt.storage.EVM.DisableWhitelistCheck):
            await hub.submit(bt.calls.EVM.disable_whitelist(disabled=True), root=True)
            say("anyone may now deploy a contract on the hub's EVM")
        await fund(hub, cfg, box)

    deployer, accounts = account("hub-deployer"), box["accounts"]
    if "transport" not in state:
        say("deploying the transport on the hub: this takes some minutes")
        state["transport"] = deploy_transport(
            evm,
            # A signer attests only blocks of the hub that GRANDPA has finalized.
            chain_metadata(network, network["rpc"], "finalized", "other"),
            deployer,
            accounts["signers"],
            pilot["threshold"],
            {
                "fee": pilot["transport_fee"],
                "ceiling": pilot["transport_fee_ceiling"],
                "beneficiary": accounts["hubAdmin"],
            },
        )
        save(progress, state)
    transport = state["transport"]["contracts"]
    say(f"the hub's Mailbox: {transport['mailbox']}. Its security module: {transport['ism']}")

    if "gateway" not in state:
        state["gateway"] = forge_script(
            "script/DeployGateway.s.sol:DeployGateway",
            evm,
            deployer,
            {
                "MAILBOX": transport["mailbox"],
                "MULTISIG": accounts["hubAdmin"],
                "GUARDIAN": accounts["guardian"],
                "TIMELOCK_DELAY": network["timelock_delay"],
                "ISM": transport["ism"],
            },
            "pilot-hub.json",
            legacy=True,
        )
        save(progress, state)
    gateway = state["gateway"]
    say(f"the gateway: {gateway['gateway']}. Its timelock: {gateway['timelock']}")

    moved = hand_over(evm, deployer, transport, gateway["timelock"])
    if moved:
        say(f"the gateway's timelock now owns the transport's {', '.join(moved)}")
    for name in ("mailbox", "proxyAdmin", "requiredHook"):
        if evm.owner(transport[name]) != to_checksum_address(gateway["timelock"]):
            die(f"the transport's {name} is not the timelock's")

    box["hub"] = {
        "name": network["name"],
        "chainId": network["chain_id"],
        "domain": network["domain"],
        "from": state["transport"]["from"],
        "transport": transport,
        **gateway,
    }
    save(BOX, box)
    say(f"wrote {BOX}: copy it to the machine that deploys the side of Base")


# ---------------------------------------------------------------- what the services read


def agent_chain(network: dict, urls: list[str], reorg_period, stack: str, deployed: dict) -> dict:
    """A chain as the transport's agents read it."""
    metadata = chain_metadata(network, urls[0], reorg_period, stack)
    metadata["rpcUrls"] = [{"http": url} for url in urls]
    transport = deployed["transport"]
    return {
        **metadata,
        "mailbox": transport["mailbox"],
        "merkleTreeHook": transport["merkleTreeHook"],
        "validatorAnnounce": transport["validatorAnnounce"],
        # The pilot's transport has none: the protocol pays the relayer's gas.
        "interchainGasPaymaster": ZERO,
        "index": {"from": deployed["from"]},
    }


def as_bytes32(address: str) -> str:
    return "0x" + bytes(12).hex() + address[2:].lower()


async def site_config(cfg: dict, base: dict) -> dict:
    """The page's configuration: the two chains, the contracts, and what it offers."""
    hub, spoke, site = cfg["hub"], cfg["base"], cfg["site"]
    services = []
    async with client(cfg["hub"]["ws"]) as chain:
        for netuid in hub["markets"]["netuids"]:
            storage = bt.storage.SubtensorModule
            hotkey = await chain.query(storage.SubnetOwnerHotkey, [netuid])
            identity = await chain.query(storage.SubnetIdentitiesV3, [netuid]) or {}
            name = identity.get("subnet_name") or f"Subnet {netuid}"
            services.append({"netuid": netuid, "name": name, "account": ss58_to_pubkey(hotkey)})
    return {
        "mode": "test",
        "notice": cfg["pilot"]["notice"],
        "hub": {"name": hub["title"], "rpcUrl": site["hub_rpc"], "bridge": hub["bridge"]["id"]},
        "spoke": {
            "name": spoke["title"],
            "chainId": spoke["chain_id"],
            "rpcUrl": site["base_rpc"],
            "explorer": spoke["explorer"],
            "nativeCurrency": {"name": "Ether", "symbol": "ETH", "decimals": 18},
        },
        "contracts": {key: base[key] for key in ("vault", "portal", "stable")},
        "markets": hub["markets"]["netuids"],
        "baskets": [hub["basket"]["id"]],
        "services": services,
        "local": {"faucet": False, "testKey": None},
    }


async def services(cfg: dict, base_file: Path) -> None:
    if not BOX.exists() or "hub" not in load(BOX):
        die("deploy the hub's side first: `pilot.sh hub`")
    box, base = load(BOX), load(base_file)
    if base["chainId"] != cfg["base"]["chain_id"]:
        die(f"{base_file} is of chain {base['chainId']}")
    save(BASE, base)
    hub, spoke = cfg["hub"], cfg["base"]

    private_directory(AGENTS)
    save(
        AGENTS / "agent-config.json",
        {
            "chains": {
                hub["name"]: agent_chain(hub, [hub["rpc"]], "finalized", "other", box["hub"]),
                spoke["name"]: agent_chain(
                    spoke, spoke["rpc"], spoke["reorg_period"], "opstack", base
                ),
            },
            "defaultRpcConsensusType": "fallback",
        },
    )
    # Each signer attests both chains with one key, and pays with it for the one
    # announcement on each chain.
    for number in range(1, cfg["pilot"]["signers"] + 1):
        key = account(f"signer-{number}").key.hex()
        write_private(
            AGENTS / f"signer-{number}.env",
            f"HYP_VALIDATOR_KEY=0x{key}\n"
            f"HYP_CHAINS_{hub['name'].upper()}_SIGNER_KEY=0x{key}\n"
            f"HYP_CHAINS_{spoke['name'].upper()}_SIGNER_KEY=0x{key}\n",
        )
    # The relayer carries the rails' messages and no others: anyone can send a message
    # through the pilot's Mailboxes, and the relayer's gas is the protocol's.
    routes = [
        (hub["domain"], box["hub"]["gateway"], spoke["domain"], base["portal"]),
        (spoke["domain"], base["portal"], hub["domain"], box["hub"]["gateway"]),
    ]
    whitelist = [
        {
            "originDomain": [origin],
            "senderAddress": as_bytes32(sender),
            "destinationDomain": [destination],
            "recipientAddress": as_bytes32(recipient),
        }
        for origin, sender, destination, recipient in routes
    ]
    write_private(
        AGENTS / "relayer.env",
        f"HYP_DEFAULTSIGNER_KEY=0x{account('relayer').key.hex()}\n"
        f"HYP_RELAYCHAINS={hub['name']},{spoke['name']}\n"
        f"HYP_WHITELIST={json.dumps(whitelist, separators=(',', ':'))}\n",
    )
    # The agents run in containers, as this user: they write here, and no other user of
    # the machine reads it. Each signer has a directory of its own for its signatures
    # and one for its records.
    signers = range(1, cfg["pilot"]["signers"] + 1)
    places = [(number, chain["name"]) for number in signers for chain in (hub, spoke)]
    directories = [HOME / "checkpoints", HOME / "db", HOME / "db" / "relayer"]
    directories += [HOME / "checkpoints" / f"{chain}-{number}" for number, chain in places]
    directories += [HOME / "db" / f"signer-{number}-{chain}" for number, chain in places]
    for directory in directories:
        private_directory(directory)

    page = json.dumps(await site_config(cfg, base), separators=(",", ":"))
    (HOME / "site.env").write_text(
        "# Written by scripts/rails/pilot/box.py: the page of the pilot.\n"
        "NEXT_PUBLIC_RAILS_ENV=test\n"
        f"NEXT_PUBLIC_RAILS_CONFIG='{page}'\n"
    )
    say(f"wrote the agents' configuration in {AGENTS}, and the page's in {HOME / 'site.env'}")


# ---------------------------------------------------------------- root's calls


async def root_validators(hub: Hub, count: int) -> list[str]:
    """The `count` validators of the root network with the most stake there."""
    storage = bt.storage.SubtensorModule
    found = []
    for uid in range(int(await hub.query(storage.SubnetworkN, [0]))):
        hotkey = await hub.query(storage.Keys, [0, uid])
        found.append((int(await hub.query(storage.TotalHotkeyAlpha, [hotkey, 0]) or 0), hotkey))
    found.sort(reverse=True)
    if len(found) < count:
        die(f"the root network has {len(found)} validators, and the basket needs {count}")
    return [hotkey for _, hotkey in found[:count]]


async def connect_bridge(hub: Hub, cfg: dict, box: dict, base: dict, spoke: Spoke) -> None:
    """Approves the bridge, names the gateway, and gives the portal its slots and limits."""
    bridge_cfg, chain_id = cfg["hub"]["bridge"], {"Evm": cfg["base"]["chain_id"]}
    bridge, portal = bridge_cfg["id"], as_bytes32(base["portal"])
    known = await hub.query(bt.storage.Tusd.Bridges, [bridge])
    if known is None:
        route = {"origin": chain_id, "domain": base["domain"], "portal": portal, "asset": "Usdc"}
        await hub.submit(
            bt.calls.Tusd.set_bridge(
                id=bridge,
                route=route,
                mint_cap=bridge_cfg["mint_cap"] * DOLLAR,
                window_limit=bridge_cfg["window_limit"] * DOLLAR,
                window_period=bridge_cfg["window_period"],
            ),
            root=True,
        )
        say(f"the hub knows the portal {base['portal']} as bridge {bridge}")
    elif known["route"]["portal"] != portal:
        die(
            f"bridge {bridge} of this chain is the portal {known['route']['portal']}. A bridge's "
            "route cannot change: give the pilot another `[hub.bridge] id` in local.toml"
        )
    if not (await hub.query(bt.storage.Tusd.Bridges, [bridge]))["enabled"]:
        await hub.submit(bt.calls.Tusd.set_bridge_enabled(id=bridge, enabled=True), root=True)

    # The gateway's account must exist before it is the gateway: the hub hands it what
    # it pays the transport, and nothing more. It holds the existential deposit.
    gateway = mirror(box["hub"]["gateway"])
    if await hub.query(bt.storage.Rails.Gateway) != gateway:
        deposit = int(await hub.chain.constant(bt.constants.Balances.ExistentialDeposit))
        if await hub.free(gateway) < deposit:
            await hub.submit(bt.calls.Balances.transfer_keep_alive(dest=gateway, value=deposit))
        await hub.submit(bt.calls.Rails.set_gateway(gateway=gateway), root=True)
        say(f"the hub's gateway is {box['hub']['gateway']}")

    # The bridge's account on the hub pays the transport for every message to Base.
    if await hub.query(bt.storage.Rails.MessageReserve, [bridge]) != bridge_cfg["message_reserve"]:
        await hub.submit(
            bt.calls.Rails.set_message_reserve(
                bridge=bridge,
                reserve=bridge_cfg["message_reserve"],
                ceiling=bridge_cfg["message_ceiling"],
            ),
            root=True,
        )
    (record,) = [b for b in await hub.chain.rails.bridges() if b["bridge"] == bridge]
    if record["message_budget"].rao < bridge_cfg["message_fund"] // 2:
        await hub.submit(
            bt.calls.Rails.fund_messages(bridge=bridge, amount=bridge_cfg["message_fund"])
        )
        say(
            f"paid {bridge_cfg['message_fund'] / UNIT:g} TAO into the bridge's account for messages"
        )

    # The portal takes an order only if it holds an order slot. Root says how many the
    # portal may hold, and the keeper has the hub send the portal its order limit.
    if await hub.query(bt.storage.Rails.MaxOrderSlots, [bridge]) != bridge_cfg["order_slots"]:
        await hub.submit(
            bt.calls.Rails.set_max_order_slots(bridge=bridge, max=bridge_cfg["order_slots"]),
            root=True,
        )
    limits = {name: value * DOLLAR for name, value in cfg["hub"]["limits"].items()}
    if await hub.query(bt.storage.Rails.BridgeLimits, [chain_id]) != limits:
        await hub.submit(bt.calls.Rails.set_bridge_limits(chain=chain_id, limits=limits), root=True)
        say("the hub has the limits of Base: " + ", ".join(
            f"{name} {value}" for name, value in cfg["hub"]["limits"].items()
        ))  # fmt: skip
    version = int(await hub.query(bt.storage.Rails.LimitsVersion, [chain_id]) or 0)

    async def copied():
        return spoke.limits_version() == version and spoke.order_slots() > 0

    await wait_for("the hub's limits and the first order slots to reach the portal", copied)
    say(
        f"the portal holds {spoke.order_slots()} order slots and version {version} of the "
        f"limits: a deposit is {spoke.limits()['min_deposit'] / DOLLAR:g} dollars or more"
    )


async def open_pool(hub: Hub, cfg: dict) -> None:
    pool = cfg["hub"]["pool"]
    if not await hub.query(bt.storage.CanonicalPool.Enabled):
        await hub.submit(bt.calls.CanonicalPool.set_enabled(enabled=True), root=True)
    caps = {name: pool[name] for name in ("per_swap", "per_window", "window")}
    if await hub.query(bt.storage.CanonicalPool.Caps) != caps:
        await hub.submit(bt.calls.CanonicalPool.set_swap_caps(caps=caps), root=True)
    say(
        f"the pool is open. One swap may pay in {pool['per_swap'] / 10_000:g}% of a reserve: "
        "the pilot's pool is small"
    )


async def open_markets(hub: Hub, cfg: dict, base: dict, spoke: Spoke) -> None:
    """Registers canonical TAO and opens a market for the alpha of each subnet."""
    bridge, markets = cfg["hub"]["bridge"]["id"], cfg["hub"]["markets"]
    if not await hub.query(bt.storage.Rails.Tokens, [bridge, "Tao"]):
        await hub.submit(
            bt.calls.Rails.register_token(bridge=bridge, asset="Tao", address=base["tao"]),
            root=True,
        )
    if await hub.query(bt.storage.Rails.TaoCap, [bridge]) != cfg["hub"]["bridge"]["tao_cap"]:
        await hub.submit(
            bt.calls.Rails.set_tao_cap(bridge=bridge, cap=cfg["hub"]["bridge"]["tao_cap"]),
            root=True,
        )
    for netuid in markets["netuids"]:
        if await hub.query(bt.storage.Rails.Markets, [netuid]) is None:
            await hub.submit(
                bt.calls.Rails.open_market(netuid=netuid, cap=markets["cap"]), root=True
            )
        if not await hub.query(bt.storage.Rails.Tokens, [bridge, {"Alpha": netuid}]):
            address = spoke.alpha_token_address(netuid)
            await hub.submit(
                bt.calls.Rails.list_market(netuid=netuid, bridge=bridge, address=address),
                root=True,
            )
    # Listing a market tells the portal to create the token.
    for netuid in markets["netuids"]:

        async def created(netuid=netuid):
            token = spoke.alpha_token(netuid)
            return token if int(token, 16) else None

        token = await wait_for(f"the portal to create the token of subnet {netuid}", created)
        say(f"subnet {netuid}: the token {spoke.symbol(token)} at {token}")


async def open_credits(hub: Hub, cfg: dict) -> None:
    """A service on each subnet that takes credits: the hotkey of the subnet's owner."""
    storage = bt.storage.SubtensorModule
    if not await hub.query(storage.GammaEnabled):
        await hub.submit(bt.calls.AdminUtils.sudo_set_gamma_enabled(enabled=True), root=True)
    for netuid in cfg["hub"]["markets"]["netuids"]:
        enable = bt.calls.AdminUtils.sudo_set_subnet_gamma_enabled(netuid=netuid, enabled=True)
        for _ in range(40):
            if await hub.query(storage.SubnetGammaEnabled, [netuid]):
                break
            # The chain takes no admin call for a subnet in the blocks before its epoch.
            call = bt.calls.Sudo.sudo(call=await hub.chain.compose(enable))
            await hub.chain.submit_call(call, hub.root)
        else:
            die(f"the hub did not enable gamma on subnet {netuid}")
        owner = await hub.query(storage.SubnetOwner, [netuid])
        service = await hub.query(storage.SubnetOwnerHotkey, [netuid])
        if not await hub.query(storage.Services, [netuid, service]):
            # The subnet's owner names the service. Root signs as the owner here.
            call = bt.calls.SubtensorModule.set_service(
                netuid=netuid, hotkey=service, url=f"{cfg['site']['url']}/swap"
            )
            await hub.submit(bt.calls.Sudo.sudo_as(who=owner, call=await hub.chain.compose(call)))
        say(f"subnet {netuid}: the service {service} takes credits")


async def open_basket(hub: Hub, cfg: dict, spoke: Spoke) -> None:
    """Opens the validator basket and lists its token on Base."""
    bridge, basket = cfg["hub"]["bridge"]["id"], cfg["hub"]["basket"]
    number = basket["id"]
    if await hub.query(bt.storage.Rails.Baskets, [number]) is None:
        validators = await root_validators(hub, len(basket["weights"]))
        constituents = [
            {
                "validator": hotkey,
                "weight": weight,
                "max_share": min(1_000_000, weight + 300_000),
                "max_stake": basket["max_stake"],
            }
            for hotkey, weight in zip(validators, basket["weights"])
        ]
        await hub.submit(
            bt.calls.Rails.open_basket(
                basket=number,
                name=basket["name"],
                symbol=basket["symbol"],
                cap=basket["cap"],
                validators=constituents,
            ),
            root=True,
        )
    if not await hub.query(bt.storage.Rails.Tokens, [bridge, {"Basket": number}]):
        address = spoke.basket_token_address(number)
        await hub.submit(
            bt.calls.Rails.list_basket(basket=number, bridge=bridge, address=address), root=True
        )

    async def created():
        token = spoke.basket_token(number)
        return token if int(token, 16) else None

    token = await wait_for("the portal to create the basket's token", created)
    say(f"basket {number}: the token {spoke.symbol(token)} at {token}")


async def connect(cfg: dict) -> None:
    if not BASE.exists():
        die("give this machine the addresses of Base first: `pilot.sh services BASE.json`")
    box, base = load(BOX), load(BASE)
    spoke = open_spoke(base, cfg["base"]["rpc"][0])
    async with client(cfg["hub"]["ws"]) as chain:
        hub = Hub(chain, cfg)
        await hub.check_root()
        await connect_bridge(hub, cfg, box, base, spoke)
        await open_pool(hub, cfg)
        await open_markets(hub, cfg, base, spoke)
        await open_credits(hub, cfg)
        await open_basket(hub, cfg, spoke)
        price = await hub.query(bt.storage.SubtensorModule.TaoUsdPrice)
        say(f"the hub counts a TAO as {int(price['accepted']) / UNIT:,.2f} dollars")
    say("the hub is connected to Base. The pool needs its first liquidity: `pilot.sh pool`")


async def pool(cfg: dict) -> None:
    """Root's account puts the tUSD that it holds into the pool, with TAO at the hub's
    price. The tUSD came over the bridge: a deposit of USDC on Base for this account."""
    async with client(cfg["hub"]["ws"]) as chain:
        hub = Hub(chain, cfg)
        provider = hub.root.coldkey.ss58_address
        held = int(await hub.query(bt.storage.Tusd.Balances, [provider]) or 0)
        # The pool takes the seed, and what root's account holds above it stays there.
        tusd = min(held, cfg["hub"]["pool"]["seed"] * DOLLAR)
        if tusd < DOLLAR:
            die(
                f"{provider} holds {held / DOLLAR:g} tUSD. Deposit USDC on Base for it first: "
                "`pilot.sh seed` on the machine with the payer's key"
            )
        price = int((await hub.query(bt.storage.SubtensorModule.TaoUsdPrice))["accepted"])
        await hub.submit(
            bt.calls.CanonicalPool.add_liquidity(
                max_tao=tusd * UNIT // price, max_tusd=tusd, min_shares=0
            )
        )
        tao = int(await hub.query(bt.storage.CanonicalPool.ReserveTao))
        reserve = int(await hub.query(bt.storage.CanonicalPool.ReserveTusd))
        period = int(await chain.constant(bt.constants.CanonicalPool.TwapPeriod))
    say(f"the pool holds {tao / UNIT:.6f} TAO and {reserve / DOLLAR:,.2f} tUSD")
    minutes = period * cfg["hub"]["block_time"] // 60
    say(
        f"the pool prices credits by its average price over {period} blocks: an order for "
        f"credits settles when the pool is that old, about {minutes} minutes from now"
    )


async def redeem(cfg: dict, address: str, dollars: float) -> None:
    """Root's account sends tUSD out of the hub: the vault on Base releases as much USDC
    to `address`. The account also pays the bridge's reserve for the message, in TAO."""
    amount = int(dollars * DOLLAR)
    async with client(cfg["hub"]["ws"]) as chain:
        hub = Hub(chain, cfg)
        provider = hub.root.coldkey.ss58_address
        held = int(await hub.query(bt.storage.Tusd.Balances, [provider]) or 0)
        if held < amount:
            die(f"{provider} holds {held / DOLLAR:g} tUSD, and this needs {dollars:g}")
        await hub.submit(
            bt.calls.Rails.bridge_out(
                bridge=cfg["hub"]["bridge"]["id"],
                source="Tusd",
                amount=amount,
                destination={"Stable": {"to": to_checksum_address(address).lower()}},
                min_out=amount,
            )
        )
    say(
        f"{dollars:g} tUSD left the hub: the vault releases {dollars:g} USDC to {address} when "
        "the message arrives on Base"
    )


# ---------------------------------------------------------------- status


async def status(cfg: dict) -> None:
    box = load(BOX) if BOX.exists() else {}
    if "accounts" not in box:
        die("nothing yet: start with `pilot.sh keys`")
    accounts, base = box["accounts"], load(BASE) if BASE.exists() else None
    hub_evm = Chain(cfg["hub"]["rpc"])
    spoke_evm = Chain(cfg["base"]["rpc"][0]) if base else None
    say("the accounts, with their TAO on the hub" + (" and their ETH on Base" if base else ""))
    names = [("relayer", accounts["relayer"]), ("keeper", accounts["keeper"])]
    names += [("guardian", accounts["guardian"])]
    names += [(f"signer {n}", a) for n, a in enumerate(accounts["signers"], start=1)]
    for name, address in names:
        line = f"  {name} {address}: {hub_evm.balance(address) / ETHER:.4f} TAO"
        if spoke_evm:
            line += f", {spoke_evm.balance(address) / ETHER:.6f} ETH"
        say(line)
    if "hub" not in box:
        say("the hub's side is not deployed: `pilot.sh hub`")
        return
    say(f"the hub's gateway: {box['hub']['gateway']}")
    if not base:
        say("the side of Base is not here: `pilot.sh services BASE.json`")
        return
    spoke = open_spoke(base, cfg["base"]["rpc"][0])
    limits = {name: value / DOLLAR for name, value in spoke.limits().items()}
    paused = spoke_evm.read(base["portal"], "paused()", [], [], ["bool"])
    say(
        f"the portal {base['portal']}: {'PAUSED, ' if paused else ''}{spoke.order_slots()} order "
        f"slots, {spoke.escrowed() / 10**6:,.2f} USDC in escrow, order {spoke.next_order()} is "
        f"next, {spoke_evm.balance(base['portal']) / ETHER:.6f} ETH for the transport's charge"
    )
    say("  its limits now, in dollars: " + ", ".join(f"{k} {v:g}" for k, v in limits.items()))
    async with client(cfg["hub"]["ws"]) as chain:
        hub = Hub(chain, cfg)
        records = [
            b for b in await chain.rails.bridges() if b["bridge"] == cfg["hub"]["bridge"]["id"]
        ]
        if not records:
            say("the hub does not know the bridge: `pilot.sh connect`")
            return
        (record,) = records
        say(
            f"the hub's bridge {record['bridge']}: {record['outstanding_tusd']} tUSD out, "
            f"{record['tao_supply']} canonical TAO, {record['order_slots']} order slots out, "
            f"{record['messages_waiting']} messages waiting, {record['message_budget']} for "
            "messages"
        )
        tao = int(await hub.query(bt.storage.CanonicalPool.ReserveTao))
        tusd = int(await hub.query(bt.storage.CanonicalPool.ReserveTusd))
        say(f"the pool: {tao / UNIT:.6f} TAO and {tusd / DOLLAR:,.2f} tUSD")


# ---------------------------------------------------------------- the guardian and the owners


def safe_executes(chain: Chain, cfg: dict, safe: str, to: str, data: str) -> None:
    """The owners of the Safe sign a call of `to`, and the guardian's key sends it: a Safe
    takes its owners' signatures from anyone."""
    arguments = [to, 0, bytes.fromhex(data[2:]), 0, 0, 0, 0, ZERO, ZERO]
    nonce = chain.read(safe, "nonce()", [], [], ["uint256"])
    digest = chain.read(safe, SAFE_HASH, [*SAFE_CALL, "uint256"], [*arguments, nonce], ["bytes32"])
    owners = [account(name) for name in account_names(cfg)["owners"]]
    # A Safe takes its owners' signatures in the order of their addresses.
    signing = sorted(owners[: cfg["pilot"]["owner_threshold"]], key=lambda o: int(o.address, 16))
    signatures = b"".join(bytes(owner.unsafe_sign_hash(digest).signature) for owner in signing)
    chain.send(
        account("guardian"),
        safe,
        calldata(SAFE_EXECUTE, [*SAFE_CALL, "bytes"], [*arguments, signatures]),
    )


def pause(cfg: dict) -> None:
    base = load(BASE)
    chain = Chain(cfg["base"]["rpc"][0])
    chain.send(account("guardian"), base["portal"], calldata("pause()", [], []))
    say(f"the guardian paused the portal {base['portal']}: it takes no order and no message")
    say("only the timelock resumes it: `pilot.sh resume --schedule`, and 48 hours")


def resume(cfg: dict, execute: bool) -> None:
    """The owners have the timelock resume the portal: they schedule the call, and when
    the timelock's delay has passed they execute it."""
    base, record = load(BASE), HOME / "resume.json"
    chain = Chain(cfg["base"]["rpc"][0])
    safe, timelock, portal = base["safe"], base["timelock"], base["portal"]
    delay = chain.read(timelock, "getMinDelay()", [], [], ["uint256"])
    if not execute:
        salt = keccak(os.urandom(32))
        save(record, {"salt": "0x" + salt.hex(), "scheduled": chain.time(), "delay": delay})
    elif not record.exists():
        die("nothing is scheduled: `pilot.sh resume --schedule` first")
    else:
        salt = bytes.fromhex(load(record)["salt"][2:])
    values = [portal, 0, bytes.fromhex(calldata("unpause()", [], [])[2:]), bytes(32), salt]
    if not execute:
        schedule = "schedule(address,uint256,bytes,bytes32,bytes32,uint256)"
        data = calldata(schedule, [*TIMELOCK_CALL, "uint256"], [*values, delay])
        safe_executes(chain, cfg, safe, timelock, data)
        say(
            f"the owners scheduled the portal's resumption. The timelock waits "
            f"{delay / 3_600:g} hours: then `pilot.sh resume --execute`"
        )
        return
    data = calldata("execute(address,uint256,bytes,bytes32,bytes32)", TIMELOCK_CALL, values)
    if chain.refusal(safe, timelock, data) is not None:
        left = load(record)["scheduled"] + delay - chain.time()
        die(f"the timelock refuses: its delay has {max(left, 0) / 3_600:.1f} hours to go")
    safe_executes(chain, cfg, safe, timelock, data)
    record.unlink()
    say("the timelock resumed the portal")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("keys")
    commands.add_parser("hub").add_argument("--fresh", action="store_true")
    commands.add_parser("services").add_argument("base", type=Path)
    for name in ("connect", "pool", "status", "pause"):
        commands.add_parser(name)
    step = commands.add_parser("resume").add_mutually_exclusive_group(required=True)
    step.add_argument("--schedule", action="store_true")
    step.add_argument("--execute", action="store_true")
    out = commands.add_parser("redeem")
    out.add_argument("address")
    out.add_argument("dollars", type=float)
    commands.add_parser("setting").add_argument("name")
    arguments = parser.parse_args()
    cfg = settings()
    match arguments.command:
        case "setting":
            value = cfg
            for part in arguments.name.split("."):
                value = value[part]
            print(value)
        case "redeem":
            asyncio.run(redeem(cfg, arguments.address, arguments.dollars))
        case "keys":
            keys(cfg)
        case "hub":
            asyncio.run(hub_side(cfg, arguments.fresh))
        case "services":
            asyncio.run(services(cfg, arguments.base))
        case "connect":
            asyncio.run(connect(cfg))
        case "pool":
            asyncio.run(pool(cfg))
        case "status":
            asyncio.run(status(cfg))
        case "pause":
            pause(cfg)
        case "resume":
            resume(cfg, arguments.execute)


if __name__ == "__main__":
    main()
