"""RemovePoolLiquidity: exact shares for a part, and no position left past one call."""

import re

import pytest

from bittensor.intents.rails import MAX_REMOVED_BINS, VIRTUAL_SHARES, RemovePoolLiquidity

HOLDER = "5HolderAddress"


class FakeSubstrate:
    def __init__(self, positions: dict[int, int]):
        self.positions = positions

    async def query_map(self, pallet, item, params):
        assert (pallet, item) == ("LiquidityBook", "Positions")
        return [((HOLDER, bin_id), shares) for bin_id, shares in self.positions.items()]

    async def query(self, pallet, item, params):
        if (pallet, item) == ("Tusd", "Balances"):
            return 0
        assert (pallet, item) == ("LiquidityBook", "Bins")
        shares = self.positions[params[0]]
        return {"shares": shares, "tao": 10**12, "tusd": 10**12}

    async def constant(self, pallet, name):
        assert (pallet, name) == ("Tusd", "MinBalance")
        return 10_000_000

    async def compose(self, call):
        return call


@pytest.mark.asyncio
async def test_a_whole_part_never_asks_for_more_shares_than_are_held():
    # 2**60 + 1 does not survive a float: int(shares * 1.0) gives 2**60.
    shares = 2**60 + 1
    intent = RemovePoolLiquidity(part="1")
    positions = await intent._positions(FakeSubstrate({7: shares}), HOLDER)
    assert positions[0][1] == shares
    half = await RemovePoolLiquidity(part="0.5")._positions(FakeSubstrate({7: shares}), HOLDER)
    assert half[0][1] == shares // 2
    assert half[0][2] == 10**12 * (shares // 2) // (shares + VIRTUAL_SHARES)


@pytest.mark.asyncio
async def test_positions_past_one_call_go_in_one_batch():
    count = MAX_REMOVED_BINS + 1
    substrate = FakeSubstrate({bin_id: 10**15 for bin_id in range(1, count + 1)})
    intent = RemovePoolLiquidity()
    intent.coldkey_address = lambda wallet: HOLDER  # type: ignore[method-assign]
    call = await intent.build(substrate, None)
    text = repr(call)
    assert "batch_all" in text
    redeemed = sorted(int(b) for b in re.findall(r"\((\d+), 1000000000000000\)", text))
    assert redeemed == list(range(1, count + 1))
