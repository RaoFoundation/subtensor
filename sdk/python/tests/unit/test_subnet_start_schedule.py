from unittest.mock import AsyncMock, call

import pytest

from bittensor.client import Client
from bittensor.hyperparams import U64_MAX
from tests.harness.fake_substrate import FakeSubstrate


@pytest.mark.parametrize(
    ("block", "delay", "earliest_start"),
    [(150, 80, 180), (None, 0, 100), (150, U64_MAX, U64_MAX)],
)
async def test_subnet_start_schedule_uses_stored_delay(block, delay, earliest_start):
    transport = FakeSubstrate()
    transport.block = 200
    transport.seed_constant("SubtensorModule", "InitialStartCallDelay", 0)
    transport.seed("SubtensorModule", "NetworkRegisteredAt", [1], 100)
    transport.seed("SubtensorModule", "StartCallDelay", [], delay)
    transport.query = AsyncMock(wraps=transport.query)
    client = Client("local", substrate=transport)

    schedule = await client.subnets.subnet_start_schedule(1, block=block)

    expected_block = 200 if block is None else block
    assert schedule == {
        "netuid": 1,
        "registered_at": 100,
        "start_call_delay": delay,
        "earliest_start_block": earliest_start,
        "current_block": expected_block,
    }
    block_hash = await transport.block_hash(expected_block)
    transport.query.assert_has_awaits(
        [
            call("SubtensorModule", "NetworkRegisteredAt", [1], block_hash=block_hash),
            call("SubtensorModule", "StartCallDelay", None, block_hash=block_hash),
        ],
        any_order=True,
    )
