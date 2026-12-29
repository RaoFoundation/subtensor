import pytest

from bittensor._substrate import RpcSubstrate
from bittensor._transport.interface import SubstrateConnection
from bittensor.client import Client
from tests.conftest import golden_codec
from tests.harness.fake_node import FakeNode


@pytest.mark.parametrize(
    "block,head_lookups",
    [pytest.param(None, 1, id="head"), pytest.param(150, 0, id="block-number")],
)
async def test_query_map_reads_all_pages_at_one_block(block, head_lookups):
    first_block = f"0x{150:064x}"
    next_block = f"0x{151:064x}"
    finalized = f"0x{149:064x}"
    head = first_block

    item = ("SubtensorModule", "Tempo")
    codec = golden_codec()
    entry = codec.storage_entry(*item)
    netuids = range(1, 102)
    keys = sorted("0x" + codec.storage_key(entry, [netuid]).hex() for netuid in netuids)
    encoded_values = {
        first_block: "0x" + codec.encode(entry.value_type, 30).hex(),
        next_block: "0x" + codec.encode(entry.value_type, 60).hex(),
    }

    def get_keys(_node, request):
        prefix, count, start_key, block_hash = request["params"]
        assert block_hash in encoded_values
        return [key for key in keys if key.startswith(prefix) and key > start_key][:count]

    def get_values(_node, request):
        nonlocal head
        page_keys, block_hash = request["params"]
        head = next_block
        value = encoded_values[block_hash]
        return [{"block": block_hash, "changes": [[key, value] for key in page_keys]}]

    node = FakeNode()
    node.handlers.update(
        chain_getHead=lambda *_: head,
        chain_getFinalizedHead=lambda *_: finalized,
        chain_getHeader=lambda _, request: {
            "number": hex(int(request["params"][0], 16)),
            "parentHash": f"0x{int(request['params'][0], 16) - 1:064x}",
        },
        chain_getBlockHash=lambda *_: first_block,
        state_getRuntimeVersion=lambda *_: {"specVersion": codec.spec_version},
        state_getKeysPaged=get_keys,
        state_queryStorageAt=get_values,
    )
    rpc = RpcSubstrate("ws://fake")
    connection = SubstrateConnection("ws://fake", connect_factory=node.connection)
    connection._runtimes._codecs.set(codec.spec_version, codec)
    rpc._substrate = connection
    client = Client("local", substrate=rpc)
    async with connection:
        rows = await client.query_map(item, block=block)

    assert len(rows) == len(netuids)
    assert {value for _, value in rows} == {30}
    assert {netuid for netuid, _ in rows} == set(netuids)
    assert sum(request["method"] == "chain_getHead" for request in node.requests) == head_lookups
    for method in ("state_getKeysPaged", "state_queryStorageAt"):
        assert [r["params"][-1] for r in node.requests if r["method"] == method] == [
            first_block,
            first_block,
        ]
