# /// script
# requires-python = ">=3.12"
# dependencies = ["websockets==17.4"]
# ///
"""Local JSON-RPC proxy that makes `state_getKeysPaged` return its start key.

try-runtime-cli v0.10.1 (frame-remote-externalities at polkadot-sdk 11be995)
scrapes keys by splitting the key space into ranges whose start keys are
expected to be returned by `state_getKeysPaged`. Substrate nodes treat
`start_key` as exclusive, so a storage key that is exactly equal to a range
start is never downloaded and the snapshot's storage root no longer matches
the block header. Which keys land on a range start depends on page
alignment, so the loss appears and disappears as state changes.

For every `state_getKeysPaged` call that has a start key, this proxy also asks
the upstream node whether that start key exists at the same block and, if it
does, returns it first (keeping the page at most `count` keys long). Ranges
that continue after an already-downloaded key drop that key again themselves,
so the only effect is that range-start keys are no longer lost. All other
traffic is forwarded unchanged.

Usage: try-runtime-keys-proxy.py UPSTREAM_WS_URL PORT
Prints "listening on ws://127.0.0.1:PORT" once ready.
"""

import asyncio
import itertools
import json
import sys

from websockets.asyncio.client import connect
from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed

UPSTREAM = sys.argv[1]
PORT = int(sys.argv[2])
WS_OPTS = {"max_size": None, "ping_interval": None}


class Side:
    """Upstream connection for the proxy's own requests."""

    def __init__(self, ws):
        self.ws = ws
        self.ids = itertools.count()
        self.waiting: dict[str, asyncio.Future] = {}

    async def run(self):
        try:
            async for message in self.ws:
                responses = json.loads(message)
                if isinstance(responses, dict):
                    # A whole-batch error carries no usable id.
                    self.fail(RuntimeError(f"upstream rejected batch: {message[:200]}"))
                    continue
                for response in responses:
                    future = self.waiting.pop(response.get("id"), None)
                    if future is not None and not future.done():
                        future.set_result(response)
        finally:
            self.fail(ConnectionError("upstream connection closed"))

    def fail(self, error):
        for future in self.waiting.values():
            if not future.done():
                future.set_exception(error)
        self.waiting.clear()

    async def batch(self, calls):
        requests = []
        futures = []
        loop = asyncio.get_running_loop()
        for method, params in calls:
            request_id = f"proxy-{next(self.ids)}"
            future = loop.create_future()
            self.waiting[request_id] = future
            futures.append(future)
            requests.append(
                {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
            )
        await self.ws.send(json.dumps(requests))
        return await asyncio.gather(*futures)


async def keys_paged_inclusive(side, request):
    prefix, count, start_key, *rest = request["params"]
    at = rest[0] if rest else None
    keys, start_hash = await side.batch(
        [
            ("state_getKeysPaged", [prefix, count, start_key, at]),
            ("state_getStorageHash", [start_key, at]),
        ]
    )
    for response in (keys, start_hash):
        if "error" in response:
            return {"jsonrpc": "2.0", "id": request["id"], "error": response["error"]}
    result = keys["result"]
    if start_hash["result"] is not None and start_key.startswith(prefix or "0x"):
        result = [start_key, *result][:count]
    return {"jsonrpc": "2.0", "id": request["id"], "result": result}


def intercepted(message):
    if '"state_getKeysPaged"' not in message:
        return None
    request = json.loads(message)
    if (
        isinstance(request, dict)
        and request.get("method") == "state_getKeysPaged"
        and isinstance(request.get("params"), list)
        and len(request["params"]) >= 3
        and request["params"][2] is not None
    ):
        return request
    return None


async def handle(client):
    async with (
        connect(UPSTREAM, **WS_OPTS) as upstream,
        connect(UPSTREAM, **WS_OPTS) as side_ws,
    ):
        side = Side(side_ws)
        send_lock = asyncio.Lock()
        tasks = set()

        async def reply(request):
            try:
                response = await keys_paged_inclusive(side, request)
            except (ConnectionError, ConnectionClosed, RuntimeError) as error:
                # Surfaced to try-runtime as an RPC error, which it retries.
                response = {
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "error": {"code": -32000, "message": f"keys proxy: {error}"},
                }
            async with send_lock:
                await client.send(json.dumps(response))

        async def client_to_upstream():
            async for message in client:
                request = intercepted(message)
                if request is None:
                    await upstream.send(message)
                else:
                    task = asyncio.create_task(reply(request))
                    tasks.add(task)
                    task.add_done_callback(tasks.discard)

        async def upstream_to_client():
            async for message in upstream:
                async with send_lock:
                    await client.send(message)

        pumps = [
            asyncio.create_task(client_to_upstream()),
            asyncio.create_task(upstream_to_client()),
            asyncio.create_task(side.run()),
        ]
        try:
            done, _ = await asyncio.wait(pumps, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                if task.exception() and not isinstance(
                    task.exception(), ConnectionClosed
                ):
                    raise task.exception()
        finally:
            for task in [*pumps, *tasks]:
                task.cancel()


async def main():
    async with serve(handle, "127.0.0.1", PORT, **WS_OPTS):
        print(f"listening on ws://127.0.0.1:{PORT}", flush=True)
        await asyncio.Future()


asyncio.run(main())
