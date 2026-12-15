from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from bittensor.intents import SwapColdkey
from bittensor.sp_core import ss58_encode

SOURCE = ss58_encode(bytes([1] * 32))
DESTINATION = ss58_encode(bytes([2] * 32))
DELEGATE = ss58_encode(bytes([3] * 32))


@pytest.mark.asyncio
async def test_swap_preflight_displays_cost_and_destination_balances():
    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(return_value={"data": {"free": 7, "reserved": 8}}),
        constant=AsyncMock(return_value=100_000_000),
    )
    preview = await SwapColdkey(DESTINATION).preflight(chain, SOURCE, SOURCE)
    assert preview.blocks == []
    assert preview.facts == [
        ("Key swap cost", "τ0.100000000 recycled on success"),
        ("Destination free TAO", "τ0.000000007"),
        ("Destination reserved TAO", "τ0.000000008"),
    ]
    chain.query.assert_awaited_once_with("System", "Account", [DESTINATION], "head")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("grants", "expect_block"),
    [
        ([{"delegate": DELEGATE, "proxy_type": "Any", "delay": 0}], None),
        (
            [{"delegate": DELEGATE, "proxy_type": "Any", "delay": 10}],
            "Any proxy grant with delay 0",
        ),
        (
            [{"delegate": DELEGATE, "proxy_type": "Staking", "delay": 0}],
            "Any proxy grant with delay 0",
        ),
        ([], None),
    ],
)
async def test_swap_preflight_checks_proxy_grant_when_proxied(grants, expect_block):
    async def query(pallet, item, params, block_hash):
        if (pallet, item) == ("System", "Account"):
            return {"data": {"free": 0, "reserved": 0}}
        if (pallet, item) == ("Proxy", "Proxies"):
            assert params == [SOURCE]
            return (grants, 0)
        raise AssertionError((pallet, item))

    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(side_effect=query),
        constant=AsyncMock(return_value=100_000_000),
    )
    preview = await SwapColdkey(DESTINATION).preflight(chain, SOURCE, DELEGATE)
    if expect_block is None:
        assert preview.blocks == []
    else:
        assert preview.blocks == [f"a proxied coldkey swap needs an {expect_block}"]
