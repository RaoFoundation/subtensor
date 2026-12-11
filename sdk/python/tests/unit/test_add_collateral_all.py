"""``add_collateral`` ``amount=all`` must exclude conviction-locked alpha.

The chain's ``do_add_collateral`` takes free stake via
``available_to_unstake_from_hotkey`` and buys any shortfall with TAO. The SDK
``all`` path must request only that free amount so ``btcli misc collateral add
--all`` never silently spends TAO to replace conviction-locked or already
collateralized alpha.
"""

from __future__ import annotations

import pytest

from bittensor.intents import build
from bittensor.result import BittensorError
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE_HOT, BOB_HOT, dev_wallet

RAO = 10**9
NETUID = 1
HOTKEY = BOB_HOT


def _seed_position(
    substrate: FakeSubstrate,
    wallet,
    *,
    stake: int,
    miner_collateral: int = 0,
    conviction_locked: int = 0,
    total: int | None = None,
) -> None:
    """Seed stake, miner collateral, and coldkey-wide availability.

    ``available`` matches ``stake_availability`` on chain: total minus
    conviction-locked mass minus every miner-collateral bond on the subnet.
    """
    coldkey = wallet.coldkey.ss58_address
    total = stake if total is None else total
    available = max(total - conviction_locked - miner_collateral, 0)
    substrate.seed_runtime(
        "StakeInfoRuntimeApi",
        "get_stake_info_for_hotkey_coldkey_netuid",
        {"stake": stake},
    )
    substrate.seed(
        "SubtensorModule",
        "MinerCollateral",
        [NETUID, HOTKEY, coldkey],
        {"locked": miner_collateral, "min_locked": 0, "drain_ratio": 0},
    )
    substrate.seed_runtime(
        "StakeInfoRuntimeApi",
        "get_stake_availability_for_coldkeys",
        {
            coldkey: {
                NETUID: {
                    "total": total,
                    "locked": conviction_locked,
                    "available": available,
                }
            }
        },
    )
    substrate.seed_runtime("SwapRuntimeApi", "current_alpha_price", RAO)


@pytest.fixture()
def wallet():
    return dev_wallet()


@pytest.fixture()
def substrate() -> FakeSubstrate:
    return FakeSubstrate()


@pytest.mark.asyncio
async def test_all_with_partial_conviction_lock_uses_only_unlocked(substrate, wallet):
    # 10 alpha staked; 4 locked under conviction → "all" must request 6, not 10.
    _seed_position(substrate, wallet, stake=10 * RAO, conviction_locked=4 * RAO)
    call = await build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": "all"},
    ).build(substrate, wallet)
    assert call.function == "add_collateral"
    assert call.params["alpha"] == 6 * RAO
    assert call.params["hotkey"] == HOTKEY
    # Limit price is still composed for a possible shortfall buy, but with
    # alpha == free stake the chain will not spend TAO.
    assert call.params["limit_price"] == int(RAO * 1.05)


@pytest.mark.asyncio
async def test_all_with_full_conviction_lock_refuses(substrate, wallet):
    _seed_position(substrate, wallet, stake=10 * RAO, conviction_locked=10 * RAO)
    with pytest.raises(BittensorError, match="nothing to lock as collateral"):
        await build(
            "add_collateral",
            {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": "all"},
        ).build(substrate, wallet)


@pytest.mark.asyncio
async def test_all_subtracts_miner_collateral_and_conviction(substrate, wallet):
    # Stake 10; 2 already miner-collateral; 3 conviction-locked → free is 5.
    # available = 10 - 3 - 2 = 5; position_free = 10 - 2 = 8; min = 5.
    _seed_position(
        substrate,
        wallet,
        stake=10 * RAO,
        miner_collateral=2 * RAO,
        conviction_locked=3 * RAO,
    )
    call = await build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": "all"},
    ).build(substrate, wallet)
    assert call.params["alpha"] == 5 * RAO


@pytest.mark.asyncio
async def test_all_caps_to_coldkey_available_across_hotkeys(substrate, wallet):
    # This hotkey holds 8 free of collateral, but conviction pins most of the
    # coldkey's subnet stake elsewhere: available is only 2.
    _seed_position(
        substrate,
        wallet,
        stake=8 * RAO,
        miner_collateral=0,
        conviction_locked=10 * RAO,
        total=12 * RAO,
    )
    call = await build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": "all"},
    ).build(substrate, wallet)
    assert call.params["alpha"] == 2 * RAO


@pytest.mark.asyncio
async def test_all_without_locks_uses_full_stake(substrate, wallet):
    _seed_position(substrate, wallet, stake=7 * RAO)
    call = await build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": "all"},
    ).build(substrate, wallet)
    assert call.params["alpha"] == 7 * RAO


@pytest.mark.asyncio
async def test_explicit_amount_unchanged_by_locks(substrate, wallet):
    # Explicit amounts are the caller's responsibility; "all" is the path that
    # must not invent a TAO shortfall from locked alpha.
    _seed_position(substrate, wallet, stake=10 * RAO, conviction_locked=9 * RAO)
    call = await build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": 1.0},
    ).build(substrate, wallet)
    assert call.params["alpha"] == RAO


@pytest.mark.asyncio
async def test_all_warning_mentions_conviction_locks(substrate, wallet):
    intent = build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": HOTKEY, "amount_alpha": "all"},
    )
    notes = await intent.warnings(substrate, wallet.coldkey.ss58_address)
    assert any("conviction" in note for note in notes)


def test_summary_names_all_free_alpha():
    intent = build(
        "add_collateral",
        {"netuid": NETUID, "hotkey_ss58": ALICE_HOT, "amount_alpha": "all"},
    )
    assert "ALL free alpha" in intent.summary()
