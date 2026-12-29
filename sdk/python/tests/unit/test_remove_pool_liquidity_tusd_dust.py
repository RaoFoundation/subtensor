"""Regression test (audit 2026-12-28, M-1).

RemovePoolLiquidity must not ask for tUSD that the pool will not pay.

`pallet_liquidity_book::Pallet::pay_tusd(.., keep_dust = true)` pays nothing when the
recipient holds no tUSD and the redemption is below `Tusd.MinBalance` (0.01 tUSD), and
`remove_for` then checks `tusd >= min_tusd` on what arrived
(pallets/liquidity-book/src/lib.rs:927-938, 1165-1172). The intent derives
`min_tusd = int(redeemed * (1 - tolerance))` from the bin's reserves alone
(sdk/python/bittensor/intents/rails.py:435-436), so a TAO-heavy position whose tUSD part
is dust cannot be withdrawn through the SDK or btcli by an account without tUSD:
the call always fails with `SlippageExceeded`.

Before the fix the first test failed with min_tusd == 4_749_999.
"""

import pytest

from bittensor.intents.rails import RemovePoolLiquidity

HOLDER = "5HolderAddress"
SHARES = 10**15
# The bin: 1000 TAO and 0.005 tUSD, all of it the holder's.
BIN = {"shares": SHARES, "tao": 10**12, "tusd": 5_000_000}
# `Tusd.MinBalance` in the runtime (runtime/src/lib.rs:2357).
TUSD_MIN_BALANCE = 10_000_000


class FakeSubstrate:
    def __init__(self, tusd_held: int):
        self.tusd_held = tusd_held

    async def query_map(self, pallet, item, params):
        assert (pallet, item) == ("LiquidityBook", "Positions")
        return [((HOLDER, 7), SHARES)]

    async def query(self, pallet, item, params=None):
        if (pallet, item) == ("LiquidityBook", "Bins"):
            return BIN
        if (pallet, item) == ("Tusd", "Balances"):
            return self.tusd_held
        if (pallet, item) == ("Tusd", "MinBalance"):
            return TUSD_MIN_BALANCE
        raise AssertionError(f"unexpected query {pallet}.{item}")

    async def constant(self, pallet, name):
        if (pallet, name) == ("Tusd", "MinBalance"):
            return TUSD_MIN_BALANCE
        raise AssertionError(f"unexpected constant {pallet}.{name}")

    async def compose(self, call):
        return call


@pytest.mark.asyncio
async def test_tusd_dust_that_the_pool_keeps_is_not_a_minimum():
    intent = RemovePoolLiquidity()
    intent.coldkey_address = lambda wallet: HOLDER  # type: ignore[method-assign]
    call = await intent.build(FakeSubstrate(tusd_held=0), None)
    assert (call.module, call.function) == ("LiquidityBook", "remove_liquidity")
    redeemed_tusd = BIN["tusd"] * SHARES // (SHARES + 1_000_000)
    assert 0 < redeemed_tusd < TUSD_MIN_BALANCE
    # The pool pays 0 tUSD to an account that holds none when the part is below the
    # minimum balance; a positive minimum makes the withdrawal fail on chain every time.
    assert call.params["min_tusd"] == 0
    # The TAO side still carries its slippage bound.
    assert call.params["min_tao"] > 0


@pytest.mark.asyncio
async def test_an_account_that_holds_tusd_keeps_its_tusd_minimum():
    intent = RemovePoolLiquidity()
    intent.coldkey_address = lambda wallet: HOLDER  # type: ignore[method-assign]
    call = await intent.build(FakeSubstrate(tusd_held=TUSD_MIN_BALANCE), None)
    assert call.params["min_tusd"] > 0
    assert await intent.warnings(FakeSubstrate(tusd_held=TUSD_MIN_BALANCE), HOLDER) == []


@pytest.mark.asyncio
async def test_the_preview_says_that_the_dust_may_stay_in_the_pool():
    warnings = await RemovePoolLiquidity().warnings(FakeSubstrate(tusd_held=0), HOLDER)
    assert len(warnings) == 1 and "may stay in the pool" in warnings[0]


class ManyBins(FakeSubstrate):
    """Bins of 0.006 tUSD each: one call of 64 bins pays well above the minimum, but
    a last call of one bin pays only because the earlier calls left tUSD behind."""

    def __init__(self, count: int, tusd_held: int = 0, tusd_per_bin: int = 6_000_000):
        super().__init__(tusd_held)
        self.count = count
        self.tusd_per_bin = tusd_per_bin

    async def query_map(self, pallet, item, params):
        return [((HOLDER, bin_id), SHARES) for bin_id in range(1, self.count + 1)]

    async def query(self, pallet, item, params=None):
        if (pallet, item) == ("LiquidityBook", "Bins"):
            return {"shares": SHARES, "tao": 10**12, "tusd": self.tusd_per_bin}
        return await super().query(pallet, item, params)


def _calls(call):
    return call.params["calls"] if call.function == "batch_all" else [call]


@pytest.mark.asyncio
async def test_each_call_of_a_batch_counts_the_tusd_the_earlier_calls_paid():
    from bittensor.intents.rails import MAX_REMOVED_BINS

    intent = RemovePoolLiquidity()
    intent.coldkey_address = lambda wallet: HOLDER  # type: ignore[method-assign]
    call = await intent.build(ManyBins(MAX_REMOVED_BINS + 1), None)
    first, last = _calls(call)
    assert first.params["min_tusd"] > TUSD_MIN_BALANCE
    # 0.006 tUSD alone is below the minimum, but the account holds the first call's tUSD.
    assert 0 < last.params["min_tusd"] < TUSD_MIN_BALANCE


@pytest.mark.asyncio
async def test_a_first_call_of_dust_does_not_count_as_paid():
    from bittensor.intents.rails import MAX_REMOVED_BINS

    intent = RemovePoolLiquidity()
    intent.coldkey_address = lambda wallet: HOLDER  # type: ignore[method-assign]
    # 64 bins of 100 units: 6400 units, far below the minimum; then one more bin.
    call = await intent.build(ManyBins(MAX_REMOVED_BINS + 1, tusd_per_bin=100), None)
    assert [c.params["min_tusd"] for c in _calls(call)] == [0, 0]
