"""Standalone two-way Discord <-> Bittensor public space bridge (zero extra dependencies).

Environment variables:
  BT_NETWORK           Node WebSocket URL or network name (default: local)
  BT_NETUID            Subnet netuid to bridge (unset = general space)
  BT_CHANNEL_ID        Space channel ID (default: 0)
  BT_WALLET            Wallet name signing Discord -> chain messages (optional for read-only)
  BT_AUTHOR            Optional coldkey SS58 when signing via a ProxyType::Messaging delegate
  DISCORD_WEBHOOK_URL  Discord channel webhook URL for chain -> Discord forwarding
  DISCORD_BOT_TOKEN    Discord bot token for Discord -> chain (needs Message Content intent)
  DISCORD_CHANNEL_ID   Discord channel ID to bridge into chain
"""

from __future__ import annotations

import asyncio
import json
import os
import urllib.request

import websockets

import bittensor as bt

DISCORD_GATEWAY = "wss://gateway.discord.gg/?v=10&encoding=json"


def _post_webhook(url: str, username: str, content: str) -> None:
    body = json.dumps({"username": username[:80], "content": content[:2000]}).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=body,
        headers={"Content-Type": "application/json", "User-Agent": "bittensor-bridge/1.0"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10):
        pass


async def chain_to_discord(
    client: bt.Client,
    netuid: int | None,
    channel_id: int,
    webhook_url: str,
    own_author_ss58: str | None,
) -> None:
    seen: set[str] = set()
    async for ev in client.messaging.subscribe_public(netuid, channel_id=channel_id):
        if ev.kind == "page" and ev.page is not None:
            for msg in ev.page.messages:
                seen.add(msg.id)
        elif ev.kind == "message" and ev.message is not None:
            msg = ev.message
            if msg.id in seen or (own_author_ss58 and msg.author == own_author_ss58):
                continue
            seen.add(msg.id)
            text = msg.text or f"<binary {len(msg.data)} B>"
            await asyncio.to_thread(_post_webhook, webhook_url, msg.author[:16], text)


async def discord_to_chain(
    client: bt.Client,
    netuid: int | None,
    channel_id: int,
    wallet: bt.Wallet,
    author: str | None,
    bot_token: str,
    discord_channel_id: str,
) -> None:
    async with websockets.connect(DISCORD_GATEWAY) as ws:
        hello = json.loads(await ws.recv())
        hb_interval = hello["d"]["heartbeat_interval"] / 1000.0
        seq: int | None = None

        async def heartbeat() -> None:
            while True:
                await asyncio.sleep(hb_interval)
                await ws.send(json.dumps({"op": 1, "d": seq}))

        hb_task = asyncio.create_task(heartbeat())
        try:
            await ws.send(
                json.dumps(
                    {
                        "op": 2,
                        "d": {
                            "token": bot_token,
                            "intents": (1 << 9) | (1 << 15),  # GUILD_MESSAGES | MESSAGE_CONTENT
                            "properties": {"os": "linux", "browser": "bittensor", "device": "bt"},
                        },
                    }
                )
            )
            async for raw in ws:
                frame = json.loads(raw)
                if frame.get("s") is not None:
                    seq = frame["s"]
                if frame.get("t") != "MESSAGE_CREATE":
                    continue
                data = frame["d"]
                if data.get("channel_id") != discord_channel_id or data.get("author", {}).get(
                    "bot"
                ):
                    continue
                content = (data.get("content") or "").strip()
                if not content:
                    continue
                user = data["author"].get("username", "discord")
                await client.messaging.send_public(
                    wallet, netuid, f"[{user}] {content}", channel_id=channel_id, author=author
                )
        finally:
            hb_task.cancel()


async def main() -> None:
    network = os.environ.get("BT_NETWORK", "local")
    netuid_env = os.environ.get("BT_NETUID")
    netuid = int(netuid_env) if netuid_env else None
    channel_id = int(os.environ.get("BT_CHANNEL_ID", "0"))
    webhook = os.environ.get("DISCORD_WEBHOOK_URL")
    bot_token = os.environ.get("DISCORD_BOT_TOKEN")
    discord_channel = os.environ.get("DISCORD_CHANNEL_ID")
    wallet_name = os.environ.get("BT_WALLET")
    author = os.environ.get("BT_AUTHOR")

    wallet = bt.Wallet(name=wallet_name) if wallet_name else None
    own_author = author or (wallet.coldkeypub.ss58_address if wallet else None)

    async with bt.Subtensor(network) as client:
        tasks = []
        if webhook:
            tasks.append(chain_to_discord(client, netuid, channel_id, webhook, own_author))
        if bot_token and discord_channel and wallet:
            tasks.append(
                discord_to_chain(
                    client, netuid, channel_id, wallet, author, bot_token, discord_channel
                )
            )
        if not tasks:
            raise SystemExit(
                "Set DISCORD_WEBHOOK_URL and/or DISCORD_BOT_TOKEN+DISCORD_CHANNEL_ID+BT_WALLET"
            )
        await asyncio.gather(*tasks)


if __name__ == "__main__":
    asyncio.run(main())
