"""The pilot's keeper: the flusher of the rails for the pilot's bridge, for as long as it
runs.

It hands the hub's messages for Base to the transport, and has the hub send the portal
its order limit when the portal is short of slots: see ../flusher.py. It signs with the
keeper's key, which holds TAO for gas and for fees and has no power that another account
lacks.

The hub's price feed is not the keeper's: the copy of Bittensor keeps the price that
mainnet had when the copy was made.
"""

from __future__ import annotations

import asyncio

from common import HOME, Rpc, account, client, keeper_wallet, load, open_spoke, settings
from flusher import Flusher


async def main() -> None:
    cfg = settings()
    box, base = load(HOME / "box.json"), load(HOME / "base.json")
    async with client(cfg["hub"]["ws"]) as chain:
        await Flusher(
            chain=chain,
            hub=Rpc(cfg["hub"]["rpc"], timeout=60.0),
            spoke=open_spoke(base, cfg["base"]["rpc"][0]),
            gateway=box["hub"]["gateway"],
            bridge=cfg["hub"]["bridge"]["id"],
            evm_key=account("keeper").key.hex(),
            wallet=keeper_wallet(),
            patience=cfg["keeper"]["patience"],
            every=cfg["keeper"]["every"],
            # The service starts the keeper again, with new connections.
            give_up_after=20,
        ).run()


if __name__ == "__main__":
    asyncio.run(main())
