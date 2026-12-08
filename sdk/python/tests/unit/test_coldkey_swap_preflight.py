from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from bittensor._transport.errors import StorageFunctionNotFound
from bittensor.intents import SwapColdkey
from bittensor.reads.accounts import coldkey_swap_announcement
from bittensor.sp_core import ss58_encode

SOURCE = ss58_encode(bytes([1] * 32))
DESTINATION = ss58_encode(bytes([2] * 32))


@pytest.mark.asyncio
async def test_legacy_runtime_reports_how_to_start_an_announcement():
    chain = SimpleNamespace(
        compose=AsyncMock(
            side_effect=ValueError(
                'missing call param "old_coldkey" for SubtensorModule.swap_coldkey'
            )
        )
    )
    with pytest.raises(ValueError, match=r"require runtime v500.*pre-v500 btcli"):
        await SwapColdkey(DESTINATION).build(chain, None)


@pytest.mark.asyncio
async def test_swap_preflight_compares_account_identity():
    alternate_prefix = ss58_encode(bytes([1] * 32), 2)
    preview = await SwapColdkey(alternate_prefix).preflight(None, SOURCE, SOURCE)
    assert preview.blocks == ["the destination is the same account as the source"]


@pytest.mark.asyncio
async def test_swap_preflight_displays_destination_and_blocks_a_recovery_locked_origin():
    chain = SimpleNamespace(
        block_hash=AsyncMock(return_value="head"),
        query=AsyncMock(side_effect=[None, 0, {"data": {"free": 7, "reserved": 8}}]),
        constant=AsyncMock(return_value=100_000_000),
    )
    preview = await SwapColdkey(DESTINATION).preflight(chain, SOURCE, SOURCE)
    assert preview.blocks == ["the source has a swap announcement, dispute, or recovery lock"]
    assert preview.facts == [
        ("Key swap cost", "τ0.100000000 recycled on success"),
        ("Destination free TAO", "τ0.000000007"),
        ("Destination reserved TAO", "τ0.000000008"),
    ]
    chain.query.assert_any_await("SubtensorModule", "ColdkeySwapDisputes", [SOURCE], "head")


@pytest.mark.asyncio
async def test_swap_status_after_storage_retirement_and_on_rpc_failure():
    view = SimpleNamespace(query=AsyncMock(side_effect=StorageFunctionNotFound("retired")))
    view.at = AsyncMock(return_value=view)
    assert await coldkey_swap_announcement(view, SOURCE) is None
    view.query.side_effect = OSError("RPC unavailable")
    with pytest.raises(OSError, match="RPC unavailable"):
        await coldkey_swap_announcement(view, SOURCE)
