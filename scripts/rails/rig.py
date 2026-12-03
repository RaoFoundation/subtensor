"""What the rig's Python scripts share: the rig's settings, its keys, and the few calls they
make on the two chains.

The scripts run in the SDK's environment (``sdk/python``) and use the SDK for everything
on Bittensor. On the spoke they sign with anvil's development keys.
"""

from __future__ import annotations

import asyncio
import json
import os
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Awaitable, Callable

from spoke import LIMIT_FIELDS, calldata, send
from spoke import Spoke as SpokeContracts

import bittensor as bt
from bittensor.evm.addresses import h160_to_ss58, pubkey_to_ss58
from bittensor.evm.rpc import EvmRpc
from bittensor.keyfiles import Keypair

REPO = Path(__file__).resolve().parents[2]
DEPLOYMENTS = REPO / "contracts" / "evm" / "deployments"


def setting(name: str) -> str:
    """A setting of the rig. scripts/rails/env.sh is the one place that defines them."""
    try:
        return os.environ[name]
    except KeyError:
        raise SystemExit(
            f"{name} is not set: run this through `just rails-up` or `just rails-e2e`, "
            "or source scripts/rails/env.sh first"
        ) from None


STATE = Path(setting("RAILS_STATE"))
MANIFEST = Path(setting("RAILS_MANIFEST"))
HUB_WS = setting("HUB_WS")
HUB_RPC = setting("HUB_RPC")
HUB_CHAIN_ID = int(setting("HUB_CHAIN_ID"))
SPOKE_NAME = setting("SPOKE_NAME")
SPOKE_RPC = setting("SPOKE_RPC")
SPOKE_BRIDGE = int(setting("SPOKE_BRIDGE"))
SPOKE_DOMAIN = int(setting("SPOKE_DOMAIN"))
SPOKE_CHAIN_ID = int(setting("SPOKE_CHAIN_ID"))

# Anvil's development accounts.
DEPLOYER_KEY = setting("DEPLOYER_KEY")
DEPLOYER = setting("DEPLOYER")
# The bridge signers: one for each validator node of the hub.
SIGNERS = setting("SIGNER_ADDRESSES").split(",")
RELAYER = setting("RELAYER")
KEEPER_KEY = setting("KEEPER_KEY")
KEEPER = setting("KEEPER")
GUARDIAN_KEY = setting("GUARDIAN_KEY")
GUARDIAN = setting("GUARDIAN")
MULTISIG_KEY = setting("MULTISIG_KEY")
USER_KEY = setting("USER_KEY")
USER = setting("USER_ADDRESS")
MULTISIG = setting("MULTISIG")
# What the rig pays into the portal for the transport's charge on orders (wei). What the
# transport charges for a message, what the hub sets aside for one, the most it pays for
# one, and what the rig pays into the spoke's account on the hub (rao).
PORTAL_TRANSPORT_FUND = int(setting("PORTAL_TRANSPORT_FUND"))
TRANSPORT_FEE = int(setting("TRANSPORT_FEE"))
MESSAGE_RESERVE = int(setting("MESSAGE_RESERVE"))
MESSAGE_CEILING = int(setting("MESSAGE_CEILING"))
MESSAGE_BUDGET = int(setting("MESSAGE_BUDGET"))
ORDER_SLOTS = int(setting("ORDER_SLOTS"))
LIMIT_PATIENCE = int(setting("LIMIT_PATIENCE"))

UNIT = 10**9
USDC = 10**6
# The TAO price the rig's oracle feeds, in dollars.
TAO_PRICE = 400

# The chain of the spoke, as the hub names it: its limits are kept under this key, and a
# payer on the spoke is this chain's id and an address.
SPOKE_CHAIN = {"Evm": SPOKE_CHAIN_ID}
# The limits that every chain starts with on the hub (`ChainLimits::PHASE_ONE`), in
# dollars with 9 decimals.
FIRST_LIMITS = {
    "escrow_cap": 50_000 * UNIT,
    "per_message": 2_000 * UNIT,
    "chain_hourly": 5_000 * UNIT,
    "netuid_hourly": 2_000 * UNIT,
    "min_deposit": 5 * UNIT,
    "basket_hourly": 2_000 * UNIT,
    "basket_cap": 25_000 * UNIT,
}
# The validator basket that the rig opens: its id, its name and its symbol.
BASKET = 1
BASKET_NAME = "Bittensor Validator Basket"
BASKET_SYMBOL = "BETA"


def portal_limits(limits: dict) -> dict:
    """The part of the hub's `limits` that a portal keeps a copy of."""
    return {name: limits[name] for name in LIMIT_FIELDS}


# The subnets the rig creates, by the name each publishes on chain.
SUBNET_NAMES = ("Chutes", "lium.io")


def dev_wallet(cold: str = "//Alice", hot: str = "//Alice//hot") -> SimpleNamespace:
    """A wallet of development keys, as the SDK's tests use one."""
    return SimpleNamespace(
        coldkey=Keypair.create_from_uri(cold),
        coldkeypub=Keypair(ss58_address=Keypair.create_from_uri(cold).ss58_address),
        hotkey=Keypair.create_from_uri(hot),
    )


# The validators the rig puts on each of its subnets.
VALIDATORS = 4
# Where the rig records the subnets whose validators the keeper keeps active.
VALIDATED = STATE / "validators.json"


def miner_wallet(index: int) -> SimpleNamespace:
    """The miner of the rig's subnet number `index`."""
    return dev_wallet("//Alice", f"//Alice//rails//{index}//miner")


def validator_wallets(index: int) -> list[SimpleNamespace]:
    """The validators of the rig's subnet number `index`."""
    return [
        dev_wallet("//Alice", f"//Alice//rails//{index}//validator//{number}")
        for number in range(VALIDATORS)
    ]


async def score_miner(chain: bt.Client, index: int, netuid: int, miner_uid: int) -> None:
    """Each validator of the subnet gives all of its weight to the subnet's miner."""
    for wallet in validator_wallets(index):
        result = await chain.execute(
            bt.intents.SetWeights(netuid=netuid, weights={miner_uid: 1}), wallet
        )
        if not result.success:
            raise RuntimeError(f"weights on subnet {netuid}: {result.message}")


def oracle_wallet() -> SimpleNamespace:
    """The account that feeds the rig's TAO price."""
    return dev_wallet("//Rails//Oracle", "//Rails//Oracle//hot")


def keeper_wallet() -> SimpleNamespace:
    """The account that signs the keeper's calls of the hub. It holds TAO for fees, and
    has no power that another account lacks."""
    return dev_wallet("//Rails//Keeper", "//Rails//Keeper//hot")


def client() -> bt.Client:
    return bt.Client(HUB_WS, fallback_endpoints=[], archive_endpoints=[])


async def submit(chain: bt.Client, call, wallet, *, root: bool = False):
    """Submits `call`, through sudo if `root`, and fails loudly if the chain refuses it."""
    if root:
        call = bt.calls.Sudo.sudo(call=await chain.compose(call))
    result = await chain.submit_call(call, wallet)
    if not result.success:
        raise RuntimeError(f"{call}: {result.message}")
    return result


async def wait_for(
    what: str,
    check: Callable[[], Awaitable[Any]],
    *,
    timeout: float = 180,
    every: float = 1.0,
) -> Any:
    """Waits until `check` returns something true, and returns it."""
    deadline = time.monotonic() + timeout
    while True:
        value = await check()
        if value:
            return value
        if time.monotonic() > deadline:
            raise TimeoutError(f"timed out waiting for {what}")
        await asyncio.sleep(every)


def mirror(address: str) -> str:
    """The account on Bittensor that an EVM address acts as."""
    return h160_to_ss58(address)


def sub_account(pallet_id: bytes, sub: bytes) -> str:
    """The keyless account a pallet derives for `sub` (`into_sub_account_truncating`)."""
    return pubkey_to_ss58((b"modl" + pallet_id + sub).ljust(32, b"\0")[:32])


def vault_account(netuid: int) -> str:
    """The hub's account that stakes on `netuid`."""
    return sub_account(b"bt/rails", b"vlt/" + netuid.to_bytes(2, "little"))


def index_hotkey(netuid: int) -> str:
    """The keyless hotkey through which the hub's alpha on `netuid` is staked."""
    return sub_account(b"subtensr", b"idx/" + netuid.to_bytes(2, "little"))


# The hub's account that holds the TAO behind all canonical TAO.
RESERVE_ACCOUNT = sub_account(b"bt/rails", b"tao/")


def load_json(path: Path) -> dict:
    return json.loads(path.read_text())


def manifest() -> dict:
    return load_json(MANIFEST)


# ---------------------------------------------------------------- the spoke


class Spoke(SpokeContracts):
    """Anvil playing Base: the rails' contracts there, and what only a local chain does."""

    def __init__(self, addresses: dict):
        super().__init__(addresses, SPOKE_RPC)

    def pass_time(self, seconds: int) -> None:
        """Moves the spoke's clock forward. The portal's hourly rates refill by the clock
        of its chain, and the rig cannot wait an hour."""
        self.rpc.call("evm_increaseTime", [hex(seconds)])
        self.rpc.call("evm_mine", [])

    def mint_stable(self, key: str, to: str, amount: int) -> None:
        self.send(
            key,
            self.stable,
            calldata("mint(address,uint256)", ["address", "uint256"], [to, amount]),
        )


async def set_limits(chain: bt.Client, spoke: Spoke, wallet, limits: dict) -> int:
    """Root sets the limits of the spoke's chain, and the portal's copy arrives.

    The hub queues a message for the portal with each change. The keeper hands it to the
    transport, the signers sign it, and the relayer delivers it. Returns the version of
    the limits.
    """
    await submit(
        chain, bt.calls.Rails.set_bridge_limits(chain=SPOKE_CHAIN, limits=limits), wallet, root=True
    )
    version = int(await chain.query(bt.storage.Rails.LimitsVersion, [SPOKE_CHAIN]) or 0)

    async def copied():
        return spoke.limits_version() == version

    await wait_for(f"version {version} of the limits to reach the portal", copied)
    return version


def timelocked(rpc: EvmRpc, timelock: str, target: str, data: str) -> None:
    """The rig's owner has `timelock` call `target` with `data`: a multisig through a
    timelock. The rig's timelock has no delay; production waits 48 hours."""
    types = ["address", "uint256", "bytes", "bytes32", "bytes32"]
    values = [target, 0, bytes.fromhex(data[2:]), bytes(32), bytes(32)]
    schedule = "schedule(address,uint256,bytes,bytes32,bytes32,uint256)"
    send(rpc, MULTISIG_KEY, timelock, calldata(schedule, [*types, "uint256"], [*values, 0]))
    send(
        rpc,
        MULTISIG_KEY,
        timelock,
        calldata("execute(address,uint256,bytes,bytes32,bytes32)", types, values),
    )
