"""Lock and conviction reads, including client-side lock projections."""

from __future__ import annotations

import asyncio
from typing import Any, Optional

from .._generated import runtime_apis as api
from .._generated import storage as st
from .._policy import evaluate_policy
from .._transport.errors import StorageFunctionNotFound
from .base import read

# Chain default for UnlockRate/MaturityRate (blocks); used when the storage
# read comes back empty instead of carrying the ValueQuery default.
_DEFAULT_LOCK_RATE = 934_866

# The pallet's ONE_YEAR: a subnet's ownership can only change after this age.
_ONE_YEAR_BLOCKS = 7200 * 365 + 1800

# Runtimes before the one-aggregate-per-hotkey layout keep the owner hotkey's
# aggregates here, keyed by whether the aggregate is perpetual.
_OWNER_LOCKS = {
    True: st.Item("SubtensorModule", "OwnerLock", "LockState"),
    False: st.Item("SubtensorModule", "DecayingOwnerLock", "LockState"),
}

# Bit 0 of `AccountFlags`: the coldkey opted into receiving locked alpha
# (the pallet's ACCOUNT_FLAGS_ACCEPT_LOCKED_ALPHA).
_ACCEPT_LOCKED_ALPHA_FLAG = 1 << 0


def _eligible_alpha(alpha_out: Any, protocol_alpha: Any, alpha_burned: Any) -> int:
    return int(
        evaluate_policy(
            "financial.reads.eligible_alpha",
            {
                "out": int(alpha_out or 0),
                "protocol": int(protocol_alpha or 0),
                "burned": int(alpha_burned or 0),
            },
        )["eligible"]
    )


async def _lock_record(view, coldkey_ss58: str, netuid: int, hotkey: str) -> Optional[dict]:
    """One lock rolled forward to now: the runtime API supplies the decayed
    ``LockState`` (``locked_mass``/``conviction``); the hotkey comes from the
    ``Lock`` storage key and perpetual mode from ``DecayingLock`` (present and
    false means the lock does not decay)."""
    state, decaying = await asyncio.gather(
        view.runtime(api.StakeInfoRuntimeApi.get_coldkey_lock, [coldkey_ss58, netuid]),
        view.query(st.SubtensorModule.DecayingLock, [coldkey_ss58, netuid]),
    )
    if not state:
        return None
    return {
        "hotkey": hotkey,
        "netuid": netuid,
        "locked_alpha": view.balance(int(state.get("locked_mass") or 0), netuid),
        "is_perpetual": decaying is not None and not bool(decaying),
    }


def _is_buy_long_side(side: Any) -> bool:
    if isinstance(side, dict):
        return "BuyLong" in side
    return str(side) == "BuyLong"


async def _buy_long_lock_hotkey(view, coldkey_ss58: str, netuid: int) -> Optional[str]:
    """Hotkey from ``Lending.BuyLongLockedCollateral(netuid, coldkey)``, or None on
    missing entry or pre-601 runtimes where the storage does not exist."""
    try:
        entry = await view.query(st.Lending.BuyLongLockedCollateral, [netuid, coldkey_ss58])
    except StorageFunctionNotFound:
        return None
    if isinstance(entry, (tuple, list)) and entry:
        return str(entry[0])
    return None


async def _buy_long_netuids(view, coldkey_ss58: str) -> list[int]:
    """Subnets where ``coldkey_ss58`` holds a buy-long in ``Lending.HolderPositions``."""
    try:
        positions = await view.query(st.Lending.HolderPositions, [coldkey_ss58])
    except StorageFunctionNotFound:
        return []
    if not isinstance(positions, (list, tuple)):
        return []
    return [
        int(item[1])
        for item in positions
        if isinstance(item, (list, tuple)) and len(item) >= 2 and _is_buy_long_side(item[0])
    ]


@read(
    "coldkey_lock",
    {"coldkey_ss58": "string", "netuid": "integer"},
    category="Locks & conviction",
    param_docs={
        "coldkey_ss58": "Coldkey whose lock to read.",
        "netuid": "Subnet to query.",
    },
)
async def coldkey_lock(view, coldkey_ss58: str, netuid: int) -> Optional[dict]:
    """Lock state for a coldkey on a subnet, or None if no lock exists.

    `locked_alpha` is denominated in the subnet's alpha and rolled forward
    (decayed) to the current block; `is_perpetual` locks do not decay.
    """
    rows = await view.query_map(st.SubtensorModule.Lock, [coldkey_ss58])
    hotkey = next((str(hk) for (nid, hk), _ in rows if int(nid) == netuid), None)
    if hotkey is None:
        hotkey = await _buy_long_lock_hotkey(view, coldkey_ss58, netuid)
    if hotkey is None:
        return None
    return await _lock_record(view, coldkey_ss58, netuid, hotkey)


@read(
    "locks_for_coldkey",
    {"coldkey_ss58": "string"},
    category="Locks & conviction",
    param_docs={"coldkey_ss58": "Coldkey whose locks to list."},
)
async def locks_for_coldkey(view, coldkey_ss58: str) -> list[dict]:
    """Every lock a coldkey holds (one per subnet), rolled forward to now."""
    rows, buy_long_netuids = await asyncio.gather(
        view.query_map(st.SubtensorModule.Lock, [coldkey_ss58]),
        _buy_long_netuids(view, coldkey_ss58),
    )
    by_netuid: dict[int, str] = {int(nid): str(hk) for (nid, hk), _ in rows}
    missing_netuids = sorted({nid for nid in buy_long_netuids if nid not in by_netuid})
    if missing_netuids:
        collateral_hotkeys = await asyncio.gather(
            *[_buy_long_lock_hotkey(view, coldkey_ss58, nid) for nid in missing_netuids]
        )
        for nid, hk in zip(missing_netuids, collateral_hotkeys):
            if hk is not None:
                by_netuid[nid] = hk
    pairs = sorted(by_netuid.items())
    records = await asyncio.gather(
        *[_lock_record(view, coldkey_ss58, nid, hk) for nid, hk in pairs]
    )
    return [r for r in records if r]


@read(
    "locks_for_hotkey",
    {"hotkey_ss58": "string", "netuid": "integer"},
    category="Locks & conviction",
    param_docs={
        "hotkey_ss58": "Hotkey the locks target.",
        "netuid": "Subnet to query.",
    },
)
async def locks_for_hotkey(view, hotkey_ss58: str, netuid: int) -> list[dict]:
    """Every coldkey's lock targeting a hotkey on a subnet, rolled forward to now.

    The reverse of ``locks_for_coldkey``: scans the ``LockingColdkeys``
    reverse index for the coldkeys with a non-zero lock pointed at the
    hotkey, then loads each lock record. This is the target-side view — a
    subnet owner can see which coldkeys are building conviction toward a
    hotkey, not just the locks their own coldkey created.
    """
    rows = await view.query_map(st.SubtensorModule.LockingColdkeys, [netuid, hotkey_ss58])
    coldkeys = sorted(
        str(key[0]) if isinstance(key, (tuple, list)) else str(key) for key, _ in rows
    )
    records = await asyncio.gather(
        *[_lock_record(view, coldkey, netuid, hotkey_ss58) for coldkey in coldkeys]
    )
    return [{"coldkey": coldkey, **record} for coldkey, record in zip(coldkeys, records) if record]


@read(
    "accepts_locked_alpha",
    {"coldkey_ss58": "string"},
    category="Locks & conviction",
    param_docs={"coldkey_ss58": "Coldkey whose locked-alpha acceptance flag to read."},
)
async def accepts_locked_alpha(view, coldkey_ss58: str) -> bool:
    """Whether a coldkey accepts incoming locked alpha transfers.

    Coldkeys reject locked alpha by default; the pallet's
    ``set_reject_locked_alpha(false)`` sets bit 0 of the coldkey's
    ``AccountFlags`` to opt in.
    """
    flags = await view.query(st.SubtensorModule.AccountFlags, [coldkey_ss58])
    return bool(int(flags or 0) & _ACCEPT_LOCKED_ALPHA_FLAG)


@read(
    "hotkey_conviction",
    {"hotkey_ss58": "string", "netuid": "integer"},
    category="Locks & conviction",
    param_docs={
        "hotkey_ss58": "Hotkey whose conviction to read.",
        "netuid": "Subnet to query.",
    },
)
async def hotkey_conviction(view, hotkey_ss58: str, netuid: int) -> dict:
    """Conviction metrics for a hotkey on a subnet.

    Returns `conviction_alpha` denominated in the subnet's alpha, rolled
    forward to the current block.
    """
    value = await view.runtime(api.StakeInfoRuntimeApi.get_hotkey_conviction, [hotkey_ss58, netuid])
    if isinstance(value, dict) and "bits" in value:
        # U64F64 fixed point in alpha rao; the integer part is the rao amount.
        return {"conviction_alpha": view.balance(int(value["bits"]) >> 64, netuid)}
    return value if isinstance(value, dict) else {"value": value}


@read(
    "most_convicted_hotkey",
    {"netuid": "integer"},
    category="Locks & conviction",
    param_docs={"netuid": "Subnet to query."},
)
async def most_convicted_hotkey(view, netuid: int) -> Optional[str]:
    """Hotkey with the highest conviction on a subnet, if any."""
    value = await view.runtime(
        api.StakeInfoRuntimeApi.get_most_convicted_hotkey_on_subnet, [netuid]
    )
    return str(value) if value else None


def _lock_state_parts(value: Any) -> tuple[int, float, int]:
    """Decode a raw ``LockState``: (locked_mass rao, conviction rao, last_update).

    Conviction is a U64F64 fixed-point number of alpha rao (``{'bits': ...}``).
    """
    if not isinstance(value, dict):
        return 0, 0.0, 0
    conviction = value.get("conviction") or 0
    if isinstance(conviction, dict):
        conviction = int(conviction.get("bits") or 0) / 2**64
    return (
        int(value.get("locked_mass") or 0),
        float(conviction),
        int(value.get("last_update") or 0),
    )


def _exp_decay(dt: float, tau: float) -> float:
    return evaluate_policy("financial.reads.lock_decay", {"dt": dt, "rate": tau})


def _project_lock(
    mass: float,
    conviction: float,
    dt: float,
    unlock_rate: float,
    maturity_rate: float,
    *,
    perpetual: bool,
    owner: bool,
) -> tuple[float, float]:
    return tuple(
        evaluate_policy(
            "financial.reads.lock_project",
            {
                "mass": mass,
                "conviction": conviction,
                "dt": dt,
                "unlock": unlock_rate,
                "maturity": maturity_rate,
                "perpetual": perpetual,
                "owner": owner,
            },
        )
    )


# One rolled lock bucket: (locked_mass rao, conviction rao, perpetual, owner).
_LockBucket = tuple[float, float, bool, bool]


def _conviction_at(
    buckets: list[_LockBucket], dt: float, unlock_rate: float, maturity_rate: float
) -> float:
    return evaluate_policy(
        "financial.reads.lock_conviction",
        {"buckets": buckets, "dt": dt, "unlock": unlock_rate, "maturity": maturity_rate},
    )


def _clears_ownership_gate(conviction: float, eligible_alpha: int) -> bool:
    return evaluate_policy(
        "financial.reads.lock_gate", {"conviction": conviction, "eligible": eligible_alpha}
    )


def _blocks_until_conviction(
    buckets: list[_LockBucket], eligible_alpha: int, unlock_rate: float, maturity_rate: float
) -> Optional[int]:
    return evaluate_policy(
        "financial.reads.lock_blocks",
        {
            "buckets": buckets,
            "eligible": eligible_alpha,
            "unlock": unlock_rate,
            "maturity": maturity_rate,
        },
    )


async def _owner_locks(view, netuid: int) -> dict[bool, Any]:
    """The owner aggregates the runtime stores apart, keyed like ``_OWNER_LOCKS``.

    A map the runtime does not have is left out, so the result is empty where
    the owner hotkey's locks are in its own aggregates.
    """

    async def _stored(perpetual: bool, item: st.Item) -> dict[bool, Any]:
        try:
            return {perpetual: await view.query(item, [netuid])}
        except StorageFunctionNotFound:
            return {}

    stored = await asyncio.gather(*(_stored(*entry) for entry in _OWNER_LOCKS.items()))
    return {perpetual: value for part in stored for perpetual, value in part.items()}


@read(
    "subnet_convictions",
    {"netuid": "integer"},
    category="Locks & conviction",
    param_docs={"netuid": "Subnet to query."},
)
async def subnet_convictions(view, netuid: int) -> dict:
    """Every hotkey with locked stake on a subnet, rolled forward to now.

    Per hotkey: locked mass, conviction, and the estimated blocks until its
    own conviction strictly exceeds 18% of the subnet's eligible alpha.
    Eligible alpha is ``SubnetAlphaOut - SubnetProtocolAlpha - AlphaBurned``
    (saturating at zero). ``change_subnet_owner_if_needed`` reassigns
    ownership when the subnet is at least ~1 year old (2,629,800 blocks) and
    the highest-conviction hotkey holds more than 18% of eligible alpha on
    its own, at which point that hotkey's coldkey becomes the subnet owner.
    The gate measures a single hotkey — exactly 18% is not enough — so
    ``leader_hotkey`` and ``leader_blocks_to_threshold`` describe the current
    conviction leader's standing against the gate, while the subnet-wide
    ``total_conviction_alpha`` is reported for context only and never gates
    the takeover. Projections assume the lock rates and alpha accounting
    stay constant.
    """
    view = await view.at()
    (
        hotkey_rows,
        decaying_rows,
        owner_locks,
        owner_hotkey,
        alpha_out,
        protocol_alpha,
        alpha_burned,
        unlock_rate,
        maturity_rate,
        registered_at,
    ) = await asyncio.gather(
        view.query_map(st.SubtensorModule.HotkeyLock, [netuid]),
        view.query_map(st.SubtensorModule.DecayingHotkeyLock, [netuid]),
        _owner_locks(view, netuid),
        view.query(st.SubtensorModule.SubnetOwnerHotkey, [netuid]),
        view.query(st.SubtensorModule.SubnetAlphaOut, [netuid]),
        view.query(st.SubtensorModule.SubnetProtocolAlpha, [netuid]),
        view.query(st.AlphaAssets.AlphaBurned, [netuid]),
        view.query(st.SubtensorModule.UnlockRate),
        view.query(st.SubtensorModule.MaturityRate),
        view.query(st.SubtensorModule.NetworkRegisteredAt, [netuid]),
    )
    now = view.block
    unlock_rate = int(unlock_rate) if unlock_rate else _DEFAULT_LOCK_RATE
    maturity_rate = int(maturity_rate) if maturity_rate else _DEFAULT_LOCK_RATE
    owner_hotkey = str(owner_hotkey) if owner_hotkey else None

    def _rolled_bucket(value: Any, *, perpetual: bool, owner: bool) -> _LockBucket:
        mass, conviction, last_update = _lock_state_parts(value)
        mass, conviction = _project_lock(
            mass,
            conviction,
            max(0, now - last_update),
            unlock_rate,
            maturity_rate,
            perpetual=perpetual,
            owner=owner,
        )
        return mass, conviction, perpetual, owner

    def _hotkey_of(key: Any) -> str:
        return str(key[0]) if isinstance(key, (tuple, list)) else str(key)

    # Where the owner aggregates are stored apart, the hotkey rows are not the owner's.
    row_owner = None if owner_locks else owner_hotkey
    buckets: dict[str, list[_LockBucket]] = {}
    for rows, perpetual in ((hotkey_rows, True), (decaying_rows, False)):
        for key, value in rows:
            hotkey = _hotkey_of(key)
            buckets.setdefault(hotkey, []).append(
                _rolled_bucket(value, perpetual=perpetual, owner=hotkey == row_owner)
            )
    for perpetual, value in owner_locks.items():
        if owner_hotkey and value:
            buckets.setdefault(owner_hotkey, []).append(
                _rolled_bucket(value, perpetual=perpetual, owner=True)
            )

    eligible_alpha = _eligible_alpha(alpha_out, protocol_alpha, alpha_burned)
    threshold = eligible_alpha * 18 / 100
    entries = []
    for hotkey, hotkey_buckets in buckets.items():
        locked = sum(mass for mass, _, _, _ in hotkey_buckets)
        conviction = sum(conviction for _, conviction, _, _ in hotkey_buckets)
        entries.append(
            {
                "hotkey": hotkey,
                "is_owner": hotkey == owner_hotkey,
                "locked_alpha": view.balance(int(locked), netuid),
                "conviction_alpha": view.balance(int(conviction), netuid),
                "pct_of_threshold": conviction / threshold if threshold else None,
                "blocks_to_threshold": _blocks_until_conviction(
                    hotkey_buckets, eligible_alpha, unlock_rate, maturity_rate
                ),
            }
        )
    entries.sort(key=lambda entry: -entry["conviction_alpha"].rao)
    leader = entries[0] if entries else None

    all_buckets = [bucket for group in buckets.values() for bucket in group]
    total_locked = sum(mass for mass, _, _, _ in all_buckets)
    total_conviction = sum(conviction for _, conviction, _, _ in all_buckets)
    return {
        "netuid": netuid,
        "block": now,
        "alpha_out": view.balance(int(alpha_out or 0), netuid),
        "protocol_alpha": view.balance(int(protocol_alpha or 0), netuid),
        "alpha_burned": view.balance(int(alpha_burned or 0), netuid),
        "eligible_alpha": view.balance(eligible_alpha, netuid),
        "threshold_alpha": view.balance(int(threshold), netuid),
        "total_locked_alpha": view.balance(int(total_locked), netuid),
        "total_conviction_alpha": view.balance(int(total_conviction), netuid),
        "leader_hotkey": leader["hotkey"] if leader else None,
        "leader_blocks_to_threshold": leader["blocks_to_threshold"] if leader else None,
        "unlock_rate": unlock_rate,
        "maturity_rate": maturity_rate,
        "owner_hotkey": owner_hotkey,
        "registered_at": int(registered_at or 0),
        "ownership_changeable_at_block": int(registered_at or 0) + _ONE_YEAR_BLOCKS,
        "hotkeys": entries,
    }
