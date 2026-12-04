"""The rig's keepers, for as long as this runs.

1. The price feed. The chain accepts a TAO price for 300 blocks. On the fast runtime
   that is 75 seconds: without a feed gamma stops minting, and credits orders return as
   refunds.
2. The flusher. It hands the hub's messages for the spoke to the transport, and has the
   hub send the portal its order limit when the portal is short of slots: see flusher.py.
3. The validators. The rig's validators score their miner again every half minute, as
   real validators do, so that they stay active and the index hotkeys keep earning.

In production the first is the root-set oracle, anyone may run the second, and the third
is what validators do.
"""

from __future__ import annotations

import asyncio
import json

from flusher import Flusher
from rig import (
    DEPLOYMENTS,
    HUB_RPC,
    KEEPER_KEY,
    LIMIT_PATIENCE,
    SPOKE_BRIDGE,
    TAO_PRICE,
    UNIT,
    VALIDATED,
    Spoke,
    client,
    keeper_wallet,
    load_json,
    oracle_wallet,
    score_miner,
)

import bittensor as bt
from bittensor.evm.rpc import EvmRpc

# Seconds between feeds: well inside the 75 seconds a price lasts.
FEED_EVERY = 20
# Seconds between looks at the hub's messages for the spoke.
FLUSH_EVERY = 2
# Seconds between the validators' weights: well inside the two minutes they stay active.
SCORE_EVERY = 30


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


async def flush() -> None:
    deployment = DEPLOYMENTS / "hub.local.json"
    spoke_deployment = DEPLOYMENTS / "spoke.local.json"
    # The contracts are deployed after this keeper starts.
    while not (deployment.exists() and spoke_deployment.exists()):
        await asyncio.sleep(FLUSH_EVERY)
    async with client() as chain:
        await Flusher(
            chain=chain,
            hub=EvmRpc(HUB_RPC),
            spoke=Spoke(load_json(spoke_deployment)),
            gateway=load_json(deployment)["gateway"],
            bridge=SPOKE_BRIDGE,
            evm_key=KEEPER_KEY,
            wallet=keeper_wallet(),
            patience=LIMIT_PATIENCE,
            every=FLUSH_EVERY,
        ).run()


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
