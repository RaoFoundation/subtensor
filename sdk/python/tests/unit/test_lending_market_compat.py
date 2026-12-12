"""Lending market read prefers LendingRuntimeApi.market_v2 and falls back to market."""

from __future__ import annotations

from bittensor.client import Client
from tests.harness.fake_substrate import FakeSubstrate


def _v1_market(**overrides) -> dict:
    """MarketViewV1: one staker yield, no ``long_staker_yield_bps``."""
    market = {
        "pool_tao": 1_000 * 10**9,
        "pool_alpha": 1_000 * 10**9,
        "spot_price": {"bits": 2**64},
        "synthetic_outstanding": 0,
        "residual_alpha": 0,
        "short_proceeds_total": 0,
        "cap_room": 9 * 10**9,
        "staker_yield_bps": 2_000,
        "base_rate_bps": 1_800,
        "long_lift_total": 0,
        "long_cap_room": 9 * 10**9,
        "long_base_rate_bps": 1_800,
        "in_emission_set": True,
        "is_dissolving": False,
    }
    market.update(overrides)
    return market


def _v2_market(**overrides) -> dict:
    """MarketView from ``market_v2``: includes ``long_staker_yield_bps``."""
    market = _v1_market(long_staker_yield_bps=5_000)
    market.update(overrides)
    return market


async def test_lending_market_falls_back_to_staker_yield_on_v1_shape():
    """Older runtimes omit market_v2; market (v1) omits long_staker_yield_bps."""
    fake = FakeSubstrate()
    fake._runtime.pop(("LendingRuntimeApi", "market_v2"), None)
    fake.missing_runtime.add(("LendingRuntimeApi", "market_v2"))
    fake.seed_runtime("LendingRuntimeApi", "market", _v1_market())
    market = await (await Client("local", substrate=fake).at()).read("lending_market", netuid=1)
    assert market["staker_yield_bps"] == 2_000
    assert market["long_staker_yield_bps"] == 2_000


async def test_lending_market_reads_long_yield_from_market_v2():
    fake = FakeSubstrate()
    fake.seed_runtime("LendingRuntimeApi", "market_v2", _v2_market())
    market = await (await Client("local", substrate=fake).at()).read("lending_market", netuid=1)
    assert market["staker_yield_bps"] == 2_000
    assert market["long_staker_yield_bps"] == 5_000


async def test_lending_market_default_harness_uses_market_v2():
    """The shared FakeSubstrate seed exposes market_v2 with the full MarketView."""
    market = await (await Client("local", substrate=FakeSubstrate()).at()).read(
        "lending_market", netuid=1
    )
    assert "long_staker_yield_bps" in market
    assert market["long_staker_yield_bps"] == market["staker_yield_bps"]
