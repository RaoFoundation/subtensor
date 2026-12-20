"""``coldkey_lock`` and ``locks_for_coldkey`` discover locks separated into
``Lending.BuyLongLockedCollateral``."""

from bittensor import Client
from tests.harness.fake_substrate import FakeSubstrate

_COLDKEY = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
_HOTKEY_A = "5FHneW46xGXgs5mUiveU4sbTyGBzmstUspZC92UhjJM694ty"
_HOTKEY_B = "5FLSigC9HGRKVhB9FiEo4Y3koPsNmBmLJbpXg2mp1hXcS59Y"


def _lock_state(locked_mass: int, block: int = 100) -> dict:
    return {"locked_mass": locked_mass, "conviction": {"bits": 0}, "last_update": block}


async def test_fully_separated_buy_long_lock_is_discovered() -> None:
    chain = FakeSubstrate()
    # Entire conviction lock moved into Lending.BuyLongLockedCollateral;
    # SubtensorModule.Lock has no row.
    chain.seed("Lending", "HolderPositions", [_COLDKEY], [("BuyLong", 3)])
    chain.seed(
        "Lending",
        "BuyLongLockedCollateral",
        [3, _COLDKEY],
        (_HOTKEY_A, _lock_state(5_000)),
    )
    chain.seed("SubtensorModule", "DecayingLock", [_COLDKEY, 3], False)
    chain.seed_runtime(
        "StakeInfoRuntimeApi",
        "get_coldkey_lock",
        lambda params: _lock_state(5_000) if params == [_COLDKEY, 3] else None,
    )

    client = Client("local", substrate=chain)
    single = await client.read("coldkey_lock", coldkey_ss58=_COLDKEY, netuid=3)
    assert single is not None
    assert single["hotkey"] == _HOTKEY_A
    assert single["netuid"] == 3
    assert single["locked_alpha"].rao == 5_000
    assert single["is_perpetual"] is True

    all_locks = await client.read("locks_for_coldkey", coldkey_ss58=_COLDKEY)
    assert len(all_locks) == 1
    assert all_locks[0]["hotkey"] == _HOTKEY_A
    assert all_locks[0]["netuid"] == 3
    assert all_locks[0]["locked_alpha"].rao == 5_000
    assert all_locks[0]["is_perpetual"] is True


async def test_partially_separated_buy_long_lock_deduplicates_by_subnet() -> None:
    chain = FakeSubstrate()
    # Subnet 1 has both an ordinary Lock row and a separated BuyLongLockedCollateral row;
    # Subnet 5 has only a separated BuyLongLockedCollateral row; Subnet 2 is a Short (ignored).
    chain.seed_map(
        "SubtensorModule",
        "Lock",
        [((_COLDKEY, 1, _HOTKEY_A), _lock_state(2_000))],
    )
    chain.seed(
        "Lending",
        "HolderPositions",
        [_COLDKEY],
        [("Short", 2), ({"BuyLong": None}, 1), ("BuyLong", 5)],
    )
    chain.seed(
        "Lending",
        "BuyLongLockedCollateral",
        [1, _COLDKEY],
        (_HOTKEY_A, _lock_state(3_000)),
    )
    chain.seed(
        "Lending",
        "BuyLongLockedCollateral",
        [5, _COLDKEY],
        (_HOTKEY_B, _lock_state(4_000)),
    )
    chain.seed("SubtensorModule", "DecayingLock", [_COLDKEY, 1], True)
    chain.seed("SubtensorModule", "DecayingLock", [_COLDKEY, 5], False)
    # get_coldkey_lock returns the combined lock mass (2_000 + 3_000 = 5_000) for subnet 1.
    chain.seed_runtime(
        "StakeInfoRuntimeApi",
        "get_coldkey_lock",
        lambda params: (
            _lock_state(5_000)
            if params == [_COLDKEY, 1]
            else _lock_state(4_000)
            if params == [_COLDKEY, 5]
            else None
        ),
    )

    client = Client("local", substrate=chain)
    single = await client.read("coldkey_lock", coldkey_ss58=_COLDKEY, netuid=1)
    assert single is not None
    assert single["hotkey"] == _HOTKEY_A
    assert single["locked_alpha"].rao == 5_000
    assert single["is_perpetual"] is False

    all_locks = await client.read("locks_for_coldkey", coldkey_ss58=_COLDKEY)
    got = [(r["netuid"], r["hotkey"], r["locked_alpha"].rao, r["is_perpetual"]) for r in all_locks]
    assert got == [
        (1, _HOTKEY_A, 5_000, False),
        (5, _HOTKEY_B, 4_000, True),
    ]


async def test_closed_and_unlocked_buy_long_positions_return_no_lock() -> None:
    chain = FakeSubstrate()
    # Closed position: no Lock, no HolderPositions, no BuyLongLockedCollateral.
    client = Client("local", substrate=chain)
    assert await client.read("coldkey_lock", coldkey_ss58=_COLDKEY, netuid=3) is None
    assert await client.read("locks_for_coldkey", coldkey_ss58=_COLDKEY) == []

    # Open buy-long backed only by unlocked alpha: present in HolderPositions,
    # absent from BuyLongLockedCollateral.
    chain.seed("Lending", "HolderPositions", [_COLDKEY], [("BuyLong", 4)])
    assert await client.read("coldkey_lock", coldkey_ss58=_COLDKEY, netuid=4) is None
    assert await client.read("locks_for_coldkey", coldkey_ss58=_COLDKEY) == []


async def test_pre_601_runtime_without_lending_collateral_storage() -> None:
    chain = FakeSubstrate()
    chain.missing_storage.update(
        {
            ("Lending", "BuyLongLockedCollateral"),
            ("Lending", "HolderPositions"),
        }
    )
    chain.seed_map("SubtensorModule", "Lock", [((_COLDKEY, 2, _HOTKEY_A), _lock_state(1_500))])
    chain.seed("SubtensorModule", "DecayingLock", [_COLDKEY, 2], False)
    chain.seed_runtime(
        "StakeInfoRuntimeApi",
        "get_coldkey_lock",
        lambda params: _lock_state(1_500) if params == [_COLDKEY, 2] else None,
    )

    client = Client("local", substrate=chain)
    assert await client.read("coldkey_lock", coldkey_ss58=_COLDKEY, netuid=9) is None
    present = await client.read("coldkey_lock", coldkey_ss58=_COLDKEY, netuid=2)
    assert present is not None
    assert present["hotkey"] == _HOTKEY_A
    assert present["locked_alpha"].rao == 1_500

    all_locks = await client.read("locks_for_coldkey", coldkey_ss58=_COLDKEY)
    assert len(all_locks) == 1
    assert all_locks[0]["netuid"] == 2
    assert all_locks[0]["locked_alpha"].rao == 1_500
