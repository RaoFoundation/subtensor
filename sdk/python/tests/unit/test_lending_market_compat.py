"""Lending market read stays compatible with LendingRuntimeApi v1 and v2 shapes."""

from __future__ import annotations

from bittensor.client import Client
from tests.harness.fake_substrate import FakeSubstrate


def _v1_market(**overrides) -> dict:
    """Pre-split MarketView: one staker yield, no ``long_staker_yield_bps``."""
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


async def test_lending_market_falls_back_to_staker_yield_on_v1_shape():
    """Older runtimes omit ``long_staker_yield_bps``; mirror short yield."""
    fake = FakeSubstrate()
    fake.seed_runtime("LendingRuntimeApi", "market", _v1_market())
    market = await (await Client("local", substrate=fake).at()).read("lending_market", netuid=1)
    assert market["staker_yield_bps"] == 2_000
    assert market["long_staker_yield_bps"] == 2_000


async def test_lending_market_reads_long_yield_on_v2_shape():
    fake = FakeSubstrate()
    fake.seed_runtime("LendingRuntimeApi", "market", _v1_market(long_staker_yield_bps=5_000))
    market = await (await Client("local", substrate=fake).at()).read("lending_market", netuid=1)
    assert market["staker_yield_bps"] == 2_000
    assert market["long_staker_yield_bps"] == 5_000


async def test_lending_market_default_harness_includes_long_staker_yield():
    """The shared FakeSubstrate market seed matches the v2 MarketView field set."""
    market = await (await Client("local", substrate=FakeSubstrate()).at()).read(
        "lending_market", netuid=1
    )
    assert "long_staker_yield_bps" in market
    assert market["long_staker_yield_bps"] == market["staker_yield_bps"]
