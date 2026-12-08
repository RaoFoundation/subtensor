"""Run with V498_NODE_BINARY and UPGRADED_NODE_BINARY on an isolated dev chain."""

import asyncio
import json
import os
import socket
import subprocess
import sys
import time
import urllib.request
from contextlib import ExitStack, contextmanager

import pytest

import bittensor as bt
from tests.harness.samples import dev_wallet


def rpc(port, method, params=()):
    request = urllib.request.Request(
        f"http://127.0.0.1:{port}",
        data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=3) as response:
        result = json.load(response)
    return result["result"]


def height(port, block_hash=None):
    return int(rpc(port, "chain_getHeader", [block_hash] if block_hash else [])["number"], 16)


def finalized(port):
    return height(port, rpc(port, "chain_getFinalizedHead"))


async def wait_for(node, predicate, description):
    deadline = time.monotonic() + 240
    while time.monotonic() < deadline:
        assert node.poll() is None, f"node exited while waiting for {description}"
        try:
            if await asyncio.to_thread(predicate):
                return
        except OSError:
            pass
        await asyncio.sleep(1)
    pytest.fail(f"timed out waiting for {description}")


@contextmanager
def run_node(binary, spec, db, rpc_port, p2p_port, *flags):
    with (db.parent / (db.name + ".log")).open("ab") as log:
        proc = subprocess.Popen(
            [
                binary,
                "--chain",
                str(spec),
                "--base-path",
                str(db),
                "--rpc-port",
                str(rpc_port),
                "--listen-addr",
                f"/ip4/127.0.0.1/tcp/{p2p_port}",
                "--no-mdns",
                "--no-telemetry",
                "--allow-private-ipv4",
                "--unsafe-force-node-key-generation",
                "--sync",
                "full",
                *flags,
            ],
            stdout=log,
            stderr=log,
        )
        try:
            yield proc
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


# A v498 node must regain finality after validator rotation using its existing database.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.asyncio
@pytest.mark.skipif(
    not all(os.getenv(k) for k in ("V498_NODE_BINARY", "UPGRADED_NODE_BINARY")),
    reason="requires the v498 and candidate node binaries",
)
async def test_binary_upgrade_finalizes_post_rotation_head_without_resync(tmp_path):
    old, new = (os.environ[k] for k in ("V498_NODE_BINARY", "UPGRADED_NODE_BINARY"))
    assert not os.path.samefile(old, new)
    spec = tmp_path / "dev.raw.json"
    with spec.open("wb") as out:
        subprocess.run(
            [new, "build-spec", "--chain", "dev", "--raw", "--disable-default-bootnode"],
            stdout=out,
            check=True,
        )
    with ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(4)]
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        port, p2p, observer_port, observer_p2p = [sock.getsockname()[1] for sock in sockets]

    with run_node(
        new,
        spec,
        tmp_path / "validator",
        port,
        p2p,
        "--one",
        "--validator",
        "--force-authoring",
        "--rpc-methods",
        "unsafe",
    ) as validator:
        await wait_for(validator, lambda: finalized(port) >= 2, "initial classical finality")
        endpoint = f"ws://127.0.0.1:{port}"
        bootnode = f"/ip4/127.0.0.1/tcp/{p2p}/p2p/{rpc(port, 'system_localPeerId')}"
        args = (spec, tmp_path / "observer", observer_port, observer_p2p, "--bootnodes", bootnode)
        with run_node(old, *args) as observer:
            await wait_for(
                observer, lambda: finalized(observer_port) >= 2, "v498 finality before handoff"
            )
            peer_id = rpc(observer_port, "system_localPeerId")
            wallet = dev_wallet()
            raw = subprocess.check_output(
                [
                    sys.executable,
                    "-m",
                    "bittensor.cli.main",
                    "--json",
                    "--network",
                    endpoint,
                    "--fallback-endpoints",
                    "none",
                    "--archive-endpoints",
                    "none",
                    "wallet",
                    "authority-keys",
                    "--account",
                    wallet.coldkey.ss58_address,
                    "--type",
                    "ml-dsa-44",
                ]
            )
            keys = json.loads(raw)

            def authority(role):
                tagged = bytes.fromhex(keys[role][2:])
                assert tagged[:2] == bytes([1, 2]) and len(tagged) == 1316
                return {"Pq": {"scheme": "MlDsa44", "public": "0x" + tagged[4:].hex()}}

            aura, grandpa = authority("aura"), authority("grandpa")
            async with bt.Client(endpoint, fallback_endpoints=[], archive_endpoints=[]) as client:
                calls = [
                    bt.calls.AdminUtils.register_slh_authority(
                        account=wallet.coldkey.ss58_address,
                        aura=aura,
                        grandpa=grandpa,
                        aura_pop=keys["aura_proof_of_possession"],
                        grandpa_pop=keys["grandpa_proof_of_possession"],
                    ),
                    bt.calls.AdminUtils.swap_authorities(new_authorities=[aura]),
                    bt.calls.AdminUtils.schedule_grandpa_change(
                        next_authorities=[(grandpa, 1)], in_blocks=0, forced=None
                    ),
                ]
                batch = bt.calls.Utility.batch_all(calls=[await client.compose(c) for c in calls])
                result = await client.submit_call(
                    bt.calls.Sudo.sudo(call=await client.compose(batch)),
                    wallet,
                    shielded=False,
                    wait_for_finalization=True,
                )
                assert result.success and result.block_hash, result.to_dict()
                assert (
                    int(
                        await client.query(
                            bt.storage.Grandpa.CurrentSetId, block=height(port, result.block_hash)
                        )
                    )
                    == 1
                )
            signal_height = height(port, result.block_hash)
            await wait_for(
                observer,
                lambda: (
                    rpc(observer_port, "chain_getBlockHash", [signal_height]) == result.block_hash
                ),
                "v498 import of the handoff header",
            )
            await wait_for(
                validator, lambda: finalized(port) >= signal_height + 2, "post-rotation finality"
            )
            target = rpc(port, "chain_getFinalizedHead")
            target_height = height(port, target)
            assert finalized(observer_port) < target_height
        with run_node(new, *args) as upgraded:
            await wait_for(
                upgraded,
                lambda: finalized(observer_port) >= target_height,
                "finality after replacing only the binary",
            )
            assert rpc(observer_port, "system_localPeerId") == peer_id
            assert rpc(observer_port, "chain_getBlockHash", [target_height]) == target
