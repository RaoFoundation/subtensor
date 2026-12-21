from types import SimpleNamespace
from unittest.mock import AsyncMock, call

import pytest

from bittensor._transport.errors import StorageFunctionNotFound
from bittensor.intents import SwapColdkey
from bittensor.reads.accounts import coldkey_swap_announcement
from bittensor.sp_core import ss58_encode

SOURCE = ss58_encode(bytes([1] * 32))
DESTINATION = ss58_encode(bytes([2] * 32))
DELEGATE = ss58_encode(bytes([3] * 32))


@pytest.mark.asyncio
async def test_swap_preflight_displays_cost_and_destination_balances():
    async def query(pallet, item, params=None, block_hash=None):
        if (pallet, item) == ("System", "Account"):
            return {"data": {"free": 7, "reserved": 8}}
        assert (pallet, item) == ("TransactionFeeParameters", "ColdkeySwapCost")
        assert params is None
        return 100_000_000

    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(side_effect=query),
    )
    preview = await SwapColdkey(DESTINATION).preflight(chain, SOURCE, SOURCE)
    assert preview.blocks == []
    assert preview.facts == [
        ("Key swap cost", "τ0.100000000 recycled on success"),
        ("Destination free TAO", "τ0.000000007"),
        ("Destination reserved TAO", "τ0.000000008"),
    ]
    chain.query.assert_has_awaits(
        [
            call("System", "Account", [DESTINATION], "head"),
            call("TransactionFeeParameters", "ColdkeySwapCost", block_hash="head"),
        ]
    )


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
    async def query(pallet, item, params=None, block_hash=None):
        if (pallet, item) == ("System", "Account"):
            return {"data": {"free": 0, "reserved": 0}}
        if (pallet, item) == ("Proxy", "Proxies"):
            assert params == [SOURCE]
            return (grants, 0)
        if (pallet, item) == ("TransactionFeeParameters", "ColdkeySwapCost"):
            assert params is None
            return 100_000_000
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


@pytest.mark.asyncio
async def test_swap_status_after_storage_retirement_and_on_rpc_failure():
    view = SimpleNamespace(query=AsyncMock(side_effect=StorageFunctionNotFound("retired")))
    view.at = AsyncMock(return_value=view)
    assert await coldkey_swap_announcement(view, SOURCE) is None
    view.query.side_effect = OSError("RPC unavailable")
    with pytest.raises(OSError, match="RPC unavailable"):
        await coldkey_swap_announcement(view, SOURCE)


@pytest.mark.asyncio
async def test_swap_preflight_falls_back_to_spec600_key_swap_cost_constant():
    async def query(pallet, item, params=None, block_hash=None):
        if (pallet, item) == ("System", "Account"):
            return {"data": {"free": 7, "reserved": 8}}
        if (pallet, item) == ("TransactionFeeParameters", "ColdkeySwapCost"):
            raise StorageFunctionNotFound(
                "TransactionFeeParameters.ColdkeySwapCost not found in this runtime"
            )
        raise AssertionError((pallet, item))

    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(side_effect=query),
        constant=AsyncMock(return_value=100_000_000),
    )
    preview = await SwapColdkey(DESTINATION).preflight(chain, SOURCE, SOURCE)
    assert preview.blocks == []
    assert preview.facts == [
        ("Key swap cost", "τ0.100000000 recycled on success"),
        ("Destination free TAO", "τ0.000000007"),
        ("Destination reserved TAO", "τ0.000000008"),
    ]
    chain.constant.assert_awaited_once_with("SubtensorModule", "KeySwapCost", "head")


@pytest.mark.asyncio
async def test_swap_preflight_preserves_explicit_zero_cost_without_fallback():
    async def query(pallet, item, params=None, block_hash=None):
        if (pallet, item) == ("System", "Account"):
            return {"data": {"free": 7, "reserved": 8}}
        assert (pallet, item) == ("TransactionFeeParameters", "ColdkeySwapCost")
        return 0

    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(side_effect=query),
        constant=AsyncMock(return_value=100_000_000),
    )
    preview = await SwapColdkey(DESTINATION).preflight(chain, SOURCE, SOURCE)
    assert preview.facts == [
        ("Key swap cost", "τ0.000000000 recycled on success"),
        ("Destination free TAO", "τ0.000000007"),
        ("Destination reserved TAO", "τ0.000000008"),
    ]
    chain.constant.assert_not_awaited()


@pytest.mark.asyncio
async def test_swap_preflight_propagates_rpc_errors_without_fallback():
    async def query(pallet, item, params=None, block_hash=None):
        if (pallet, item) == ("System", "Account"):
            return {"data": {"free": 7, "reserved": 8}}
        if (pallet, item) == ("TransactionFeeParameters", "ColdkeySwapCost"):
            raise OSError("RPC unavailable")
        raise AssertionError((pallet, item))

    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(side_effect=query),
        constant=AsyncMock(return_value=100_000_000),
    )
    with pytest.raises(OSError, match="RPC unavailable"):
        await SwapColdkey(DESTINATION).preflight(chain, SOURCE, SOURCE)
    chain.constant.assert_not_awaited()
