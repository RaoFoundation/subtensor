"""Shared helpers for CLI commands that aggregate wallet or chain data.

Units are kept explicit end to end: ``free`` is exact on-chain TAO; stake is a
list of per-subnet alpha positions (each subnet's own currency); the only TAO
scalar derived from those positions is ``stake_value`` — a spot-price mark that
excludes the slippage and fees a real unstake would incur. Accrued basket
yield is a separate realizable TAO quote (root fund entitlement, not a mark
of the positions). Alpha amounts are never summed across subnets.
"""

from __future__ import annotations

import asyncio
from typing import Any, Optional

from .. import config as cfg
from .. import wallets
from .._generated import runtime_apis as api
from .._generated import storage as st
from ..balance import Balance
from ..client import Client
from ..reads import Neuron, StakePosition, StakeValuation
from ..receiving import account_for_read
from ..settings import RAO_PER_TAO, U16_MAX
from ..snapshot import Snapshot

STAKE_VALUE_BASIS = "spot price; excludes slippage/fees of an actual unstake"

# Positions whose spot TAO value is below this are hidden from human tables
# (JSON always carries every position). τ0.001 = 1_000_000 rao.
DUST_VALUE_TAO = 0.001


def format_balance(balance: Balance, decimals: int = 3) -> str:
    """Format a balance for human CLI output without exposing rao precision.

    ``Balance.__str__`` intentionally keeps all nine decimal places for exact
    diagnostics and backwards compatibility. Human wallet summaries only need
    millitao precision, while JSON output continues to carry the exact value.
    """
    return f"{balance.unit}{balance.decimal:,.{decimals}f}"


def split_dust(records: list[dict]) -> tuple[list[dict], list[dict]]:
    """Split stake/delegation records into (kept, dust) by spot TAO value.

    Whole records below the threshold are dust; within kept records that carry
    a per-hotkey ``positions`` breakdown, dust positions are pruned from the
    human view and returned as dust too.
    """
    kept: list[dict] = []
    dust: list[dict] = []
    for record in records:
        if record["value_tao"] < DUST_VALUE_TAO:
            dust.append(record)
            continue
        positions = record.get("positions")
        if positions:
            dusty = [p for p in positions if p["value_tao"] < DUST_VALUE_TAO]
            if dusty:
                dust.extend(dusty)
                record = {
                    **record,
                    "positions": [p for p in positions if p["value_tao"] >= DUST_VALUE_TAO],
                }
        kept.append(record)
    return kept, dust


def dust_note(dust: list[dict]) -> str:
    total = sum(r["value_tao"] for r in dust)
    subnets = sum(1 for r in dust if "positions" in r)
    positions = len(dust) - subnets
    parts = []
    if subnets:
        parts.append(f"{subnets} dust subnet{'s' if subnets != 1 else ''}")
    if positions:
        parts.append(f"{positions} dust position{'s' if positions != 1 else ''}")
    return (
        f"[dim]{' and '.join(parts)} hidden "
        f"(each < τ{DUST_VALUE_TAO}, ≈ τ{total:.6f} total) — pass --dust to show[/dim]"
    )


def list_coldkeys(path: str) -> list[tuple[str, str]]:
    """Return ``(wallet_name, coldkey_ss58)`` for every coldkey under ``path``."""
    out: list[tuple[str, str]] = []
    for ck in wallets.list_wallets_detailed(path):
        if ck.ss58:
            out.append((ck.name, ck.ss58))
    return out


def list_wallets_with_hotkeys(
    path: str,
) -> list[tuple[str, str, list[tuple[str, str]]]]:
    """Return ``(wallet_name, coldkey_ss58, [(hotkey_name, hotkey_ss58), ...])``.

    Only wallets with a readable coldkeypub are included. Hotkeys without a
    readable ss58 are skipped. Used by ``wallet registrations``.
    """
    out: list[tuple[str, str, list[tuple[str, str]]]] = []
    for ck in wallets.list_wallets_detailed(path):
        if not ck.ss58:
            continue
        hotkeys = [(hk.name, hk.ss58) for hk in ck.hotkeys if hk.ss58]
        out.append((ck.name, ck.ss58, hotkeys))
    return out


def hotkey_name_map(path: str) -> dict[str, str]:
    """Map hotkey ss58 -> local hotkey name for every wallet under ``path``."""
    out: dict[str, str] = {}
    for ck in wallets.list_wallets_detailed(path):
        for hk in ck.hotkeys:
            if hk.ss58:
                out.setdefault(hk.ss58, hk.name)
    return out


def local_address_names(path: str) -> dict[str, str]:
    """Map ss58 -> local name: wallet hotkeys plus address-book contacts."""
    out = hotkey_name_map(path)
    for entry in cfg.load_addresses():
        address, name = entry.get("address"), entry.get("name")
        if address and name:
            out.setdefault(address, name)
    return out


async def chain_identity_names(client: Client, hotkey_ss58s: list[str]) -> dict[str, str]:
    """Map hotkey ss58 -> on-chain identity name (via the hotkey's owner coldkey).

    Only hotkeys whose owner published an identity with a name appear in the
    result. Used to label stake accounts we have no local name for.
    """
    identities = await client.read("hotkey_identities", hotkey_ss58s=hotkey_ss58s)
    out: dict[str, str] = {}
    for hotkey, identity in identities.items():
        name = identity.get("name")
        if name:
            out[hotkey] = str(name)
    return out


def netuid_groups(
    positions: list[StakePosition],
    valuation: StakeValuation,
    hotkey_names: dict[str, str],
    identity_names: Optional[dict[str, str]] = None,
    extra: Optional[dict] = None,
    takes: Optional[dict[tuple[int, str], float]] = None,
    uids: Optional[dict[tuple[int, str], int]] = None,
) -> list[dict]:
    """Collapse positions to per-netuid groups for the human view: the subnet
    total plus a per-hotkey breakdown (largest first), hotkeys labeled with
    their local wallet name when one exists, else their on-chain identity name.

    ``takes`` maps ``(netuid, hotkey)`` to a delegate's take fraction; matching
    positions carry it so the renderer can annotate delegated stake in place
    (zero takes are dropped — they'd annotate almost every leaf with noise).

    ``uids`` maps ``(netuid, hotkey)`` to the hotkey's UID on that subnet (see
    :func:`position_uids`); matching positions carry it so the renderer can
    show where the hotkey is registered.
    """
    identity_names = identity_names or {}
    takes = takes or {}
    uids = uids or {}
    by_netuid: dict[int, list[StakePosition]] = {}
    for pos in positions:
        by_netuid.setdefault(pos.netuid, []).append(pos)
    groups: list[dict] = []
    for netuid in sorted(by_netuid):
        group = by_netuid[netuid]
        subnet_state = group[0].subnet_state
        automatic_payout_note = {
            "pending_dissolution": "pending automatic payout",
            "dissolving": "automatic payout in progress",
        }.get(subnet_state.value if subnet_state is not None else "")
        # The per-position balances were symbol-tagged at decode; the group sum
        # keeps the same subnet's symbol.
        stake = Balance(sum(p.stake.rao for p in group), netuid, group[0].stake.symbol)
        value = valuation.spot_value(stake)
        groups.append(
            {
                **(extra or {}),
                "netuid": netuid,
                "stake": str(stake),
                "value": str(value),
                "value_tao": value.tao,
                "subnet_state": subnet_state.value if subnet_state is not None else None,
                "note": automatic_payout_note,
                "positions": [
                    {
                        "stake": str(p.stake),
                        "value": str(valuation.spot_value(p.stake)),
                        "value_tao": valuation.spot_value(p.stake).tao,
                        "hotkey": p.hotkey,
                        "label": hotkey_names.get(p.hotkey)
                        or identity_names.get(p.hotkey, p.hotkey),
                        "named": p.hotkey in hotkey_names,
                        "identity": p.hotkey not in hotkey_names and p.hotkey in identity_names,
                        "take": takes.get((p.netuid, p.hotkey)) or None,
                        "uid": uids.get((p.netuid, p.hotkey)),
                    }
                    for p in sorted(group, key=lambda p: -p.stake.rao)
                ],
            }
        )
    return groups


STAKE_LIST_TITLE = "stake (per-subnet currency: TAO on netuid 0, alpha elsewhere)"

# Root yield is not auto-claimed; stakers must run ``btcli root claim``.
ROOT_AUTO_CLAIM = False


def root_staked(positions: list[StakePosition]) -> Balance:
    """Principal on netuid 0 (TAO). Accrued basket yield is not included."""
    return Balance.from_rao(sum(p.stake.rao for p in positions if p.netuid == 0))


def personal_yield_ratio(accrued: Balance, staked: Balance) -> Optional[float]:
    """``accrued / staked``. Not APY — that needs history the chain does not store."""
    if staked.rao <= 0:
        return None
    return accrued.rao / staked.rao


def has_root_yield_context(accrued: Balance, staked: Balance) -> bool:
    """True when the coldkey has root principal or unclaimed basket yield."""
    return accrued.rao > 0 or staked.rao > 0


def root_yield_record(accrued: Balance, staked: Balance) -> dict[str, object]:
    """JSON fields for accrued basket yield (coldkey-wide, not per position)."""
    return {
        "accrued_basket_yield": accrued,
        "accrued_basket_yield_tao": accrued.tao,
        "root_staked": staked,
        "root_staked_tao": staked.tao,
        # accrued / staked. Not APY; validator ``lifetime_return`` is the fund.
        "personal_yield": personal_yield_ratio(accrued, staked),
        "auto_claim": ROOT_AUTO_CLAIM,
    }


def format_root_yield_value(accrued: Balance, staked: Balance) -> str:
    """Human amount, plus ``accrued / staked`` when principal is non-zero."""
    ratio = personal_yield_ratio(accrued, staked)
    if ratio is None:
        return str(accrued)
    return f"{accrued}  ({ratio:.2%} of root stake)"


def combine_root_yields(pairs: list[tuple[Balance, Balance]]) -> dict[str, object]:
    """Sum many ``(accrued, root_staked)`` pairs into one yield record."""
    accrued = Balance.from_rao(sum(item[0].rao for item in pairs))
    staked = Balance.from_rao(sum(item[1].rao for item in pairs))
    return root_yield_record(accrued, staked)


def enrich_stake_records_with_root_yield(
    records: list[dict],
    owed_by_ss58: dict[str, Balance],
    staked_by_ss58: dict[str, Balance],
    *,
    default_ss58: Optional[str] = None,
) -> None:
    """Copy coldkey-wide basket-yield fields onto flat stake-list JSON rows."""
    for record in records:
        ss58 = record.get("coldkey") or default_ss58
        if not ss58:
            continue
        accrued = owed_by_ss58.get(ss58, Balance.from_rao(0))
        staked = staked_by_ss58.get(ss58, Balance.from_rao(0))
        record.update(root_yield_record(accrued, staked))


async def fetch_root_basket_owed_for_coldkeys(
    client: Client, coldkey_ss58s: list[str]
) -> dict[str, Balance]:
    """Realizable TAO each coldkey would get by claiming root dividends now."""
    if not coldkey_ss58s:
        return {}
    values = await asyncio.gather(
        *[client.read("root_basket_owed", coldkey_ss58=ss58) for ss58 in coldkey_ss58s]
    )
    return {ss58: value for ss58, value in zip(coldkey_ss58s, values)}


def annotate_stake_groups_with_locks(
    groups: list[dict],
    locks_by_netuid: dict[int, dict],
    availability_by_netuid: dict[int, dict],
    hotkey_names: dict[str, str],
    identity_names: Optional[dict[str, str]] = None,
) -> None:
    """Annotate stake-list groups with free/locked totals and lock-hotkey hints.

    Mutates ``groups`` in place. A subnet note shows ``locked · free`` when any
    mass is locked; positions whose hotkey is not the lock target get a leaf
    note so the split "lock → owner, stake → vali" setup is obvious.
    """
    identity_names = identity_names or {}
    for group in groups:
        netuid = int(group["netuid"])
        avail = availability_by_netuid.get(netuid)
        lock = locks_by_netuid.get(netuid)
        availability_notes: list[str] = []
        if group.get("subnet_state") in {"pending_dissolution", "dissolving"}:
            availability_notes.append("unavailable for manual unstaking")
        if not avail and not lock:
            if availability_notes:
                group["availability_note"] = " · ".join(availability_notes)
            continue
        locked = avail["locked"] if avail else None
        available = avail["available"] if avail else None
        notes: list[str] = []
        lock_hotkey = lock["hotkey"] if lock else None
        lock_label = None
        if lock_hotkey and locked is not None and locked.rao > 0:
            lock_label = (
                hotkey_names.get(lock_hotkey) or identity_names.get(lock_hotkey) or lock_hotkey
            )
            # Keep the header note short — long locked/free figures sit on the
            # stake line (see ``availability_note``) so they are not clipped.
            notes.append(f"lock → {lock_label}")
        if locked is not None and locked.rao > 0:
            # Locked mass is a subnet-level figure (per coldkey+netuid), not a
            # per-position one; renderers show it once per subnet.
            group["locked"] = str(locked)
            group["locked_amount"] = locked.amount
            if available is not None:
                # Bare amounts: ``stake_list`` shows the subnet's isolated
                # token symbol on the header line, and a leading RTL unit
                # before "locked · <available> free" flips auto-direction bidi
                # lines RTL under UAX #9 P2/P3.
                bare_locked = str(locked).removeprefix(locked.unit).removesuffix(locked.unit)
                bare_available = (
                    str(available).removeprefix(available.unit).removesuffix(available.unit)
                )
                availability_notes.append(f"{bare_locked} locked · {bare_available} free")
        if availability_notes:
            group["availability_note"] = " · ".join(availability_notes)
        if notes:
            existing = group.get("note")
            group["note"] = " · ".join([existing, *notes] if existing else notes)
        if not lock_hotkey or not lock_label:
            continue
        for position in group.get("positions", []):
            if position.get("hotkey") == lock_hotkey:
                continue
            leaf = f"lock on {lock_label}"
            prior = position.get("note")
            position["note"] = f"{prior} · {leaf}" if prior else leaf


def enrich_stake_records_with_locks(
    records: list[dict],
    locks_by_netuid: dict[int, dict],
    availability_by_netuid: dict[int, dict],
) -> None:
    """Add subnet-level lock/availability fields onto flat stake-list JSON rows."""
    for record in records:
        netuid = int(record["netuid"])
        avail = availability_by_netuid.get(netuid)
        lock = locks_by_netuid.get(netuid)
        if avail:
            record["locked"] = str(avail["locked"])
            record["locked_amount"] = avail["locked"].amount
            record["available"] = str(avail["available"])
            record["available_amount"] = avail["available"].amount
        if lock and avail and avail["locked"].rao > 0:
            record["lock_hotkey"] = lock["hotkey"]
            record["is_perpetual"] = bool(lock.get("is_perpetual"))


def human_balance_fields(row: dict) -> dict:
    """Compact human view of a balance row; the full record (``*_tao`` duplicates,
    basis string) is for JSON consumers."""
    fields = {
        "wallet": f"{row['wallet']} ({row['coldkey']})",
        "free": format_balance(row["free"]),
        "alpha": f"{row['stake_positions']} positions · {row['stake_subnets']} subnets",
    }
    beta_tokens = row.get("beta_tokens")
    if beta_tokens is not None:
        validators = int(row.get("beta_validators") or 0)
        suffix = "validator" if validators == 1 else "validators"
        fields["beta"] = f"{beta_tokens:,.9f} β · {validators} {suffix}" if validators else "—"
    fields["beta_value"] = f"{format_balance(row['beta_value'])}  (claimable root dividends)"
    fields["alpha_value"] = f"{format_balance(row['stake_value'])}  (spot, excl. slippage/fees)"
    if row.get("locked_subnets"):
        fields["locked_value"] = (
            f"{format_balance(row['locked_value'])}  "
            f"({row['locked_subnets']} subnets; part of alpha_value)"
        )
    fields["total_value"] = format_balance(row["total_value"])
    fields["block"] = row["block"]
    return fields


def _wallet_balance_row(
    name: str, coldkey_ss58: str, free: Balance, valuation: StakeValuation, basket_owed: Balance
) -> dict[str, object]:
    """One wallet's balance row: exact free TAO, spot-valued stake (alpha),
    and the claimable root basket entitlement (beta)."""
    total_value = free + valuation.stake_value + basket_owed
    return {
        "wallet": name,
        "coldkey": coldkey_ss58,
        "free": free,
        "free_tao": free.tao,
        "stake_positions": len(valuation.positions),
        "stake_subnets": len({p.netuid for p in valuation.positions}),
        "stake_value": valuation.stake_value,
        "stake_value_tao": valuation.stake_value.tao,
        # Accrued root dividends (`root_basket_owed`): the TAO a coldkey-wide
        # `claim_root` would realize now, at slippage-aware pool depth.
        "beta_value": basket_owed,
        "beta_value_tao": basket_owed.tao,
        "total_value": total_value,
        "total_value_tao": total_value.tao,
        "stake_value_basis": STAKE_VALUE_BASIS,
        "block": valuation.block,
    }


async def fetch_coldkey_balances_and_valuations(
    client: Client, coldkeys: list[tuple[str, str]]
) -> tuple[dict[str, Balance], dict[str, StakeValuation]]:
    """Free balances and block-pinned stake valuations for many coldkeys, batched."""
    ss58s = [ss58 for _, ss58 in coldkeys]
    accounts = await account_for_read(client, ss58s)
    valuations = await client.read("stake_value_for_coldkeys", coldkey_ss58s=accounts)
    block = next(iter(valuations.values())).block if valuations else None
    free_by_addr = await client.balances.get_many(accounts, block=block)
    return (
        {address: free_by_addr[account] for address, account in zip(ss58s, accounts)},
        {address: valuations[account] for address, account in zip(ss58s, accounts)},
    )


async def _locked_value(
    client: Client, coldkey_ss58: str, valuation: StakeValuation
) -> tuple[Balance, int]:
    """Spot TAO value of the coldkey's locked stake and the subnets it spans.

    Locks pin existing stake positions, so this is a subset of ``stake_value``,
    not an addition to it. One runtime call covers every staked subnet
    (``get_stake_availability_for_coldkeys`` returns rolled-forward locked mass
    per netuid — the same figure as per-subnet ``coldkey_lock`` reads).
    """
    netuids = sorted({p.netuid for p in valuation.positions})
    if not netuids:
        return Balance(0), 0
    coldkey_ss58 = await account_for_read(client, coldkey_ss58)
    availability = await client.runtime(
        api.StakeInfoRuntimeApi.get_stake_availability_for_coldkeys,
        [[coldkey_ss58], netuids],
        block=valuation.block,
    )
    per_netuid = (availability or {}).get(coldkey_ss58) or {}
    locked_rao = 0
    subnets = 0
    for netuid, entry in per_netuid.items():
        locked = Balance.from_rao(int(entry.get("locked") or 0), int(netuid))
        if not locked.rao:
            continue
        locked_rao += valuation.spot_value(locked).rao
        subnets += 1
    return Balance(locked_rao), subnets


async def coldkey_lock_context(
    client: Client, coldkey_ss58: str, positions: list[StakePosition]
) -> tuple[dict[int, dict], dict[int, dict]]:
    """A coldkey's conviction locks and free/locked stake split, keyed by netuid.

    Returns ``(locks_by_netuid, availability_by_netuid)`` — the inputs of
    :func:`annotate_stake_groups_with_locks` and
    :func:`enrich_stake_records_with_locks`. Only subnets present in
    ``positions`` are queried; both reads collapse to one runtime call each.
    """
    netuids = sorted({p.netuid for p in positions})
    locks, availability = await asyncio.gather(
        client.read("locks_for_coldkey", coldkey_ss58=coldkey_ss58),
        client.read(
            "stake_availability_for_coldkey",
            coldkey_ss58=coldkey_ss58,
            netuids=netuids,
        ),
    )
    locks_by_netuid = {int(lock["netuid"]): lock for lock in locks}
    availability_by_netuid = {int(row["netuid"]): row for row in availability}
    return locks_by_netuid, availability_by_netuid


async def wallet_balance_row(client: Client, name: str, coldkey_ss58: str) -> dict[str, object]:
    """Free TAO, spot-valued stake, basket entitlement, locked and total value
    for one coldkey."""
    valuation = await client.read("stake_value_for_coldkey", coldkey_ss58=coldkey_ss58)
    account = await account_for_read(client, coldkey_ss58)
    free, (locked_value, locked_subnets), owed_by_addr, positions = await asyncio.gather(
        client.balances.get(coldkey_ss58, block=valuation.block),
        _locked_value(client, coldkey_ss58, valuation),
        fetch_root_basket_owed_for_coldkeys(client, [coldkey_ss58]),
        client.runtime(api.BetaBasketRuntimeApi.get_root_basket_positions, [account]),
    )
    owed = owed_by_addr.get(coldkey_ss58) or Balance.from_rao(0)
    row = _wallet_balance_row(name, coldkey_ss58, free, valuation, owed)
    row["locked_value"] = locked_value
    row["locked_value_tao"] = locked_value.tao
    row["locked_subnets"] = locked_subnets
    # Beta token holdings: the stable count that grows with accruals and
    # shrinks with claims; `beta_value` is what those tokens realize now.
    # One beta token is 10^9 raw chain units (par τ1 at fund inception).
    row["beta_tokens"] = sum(int(beta) for _, beta, _ in positions or []) / RAO_PER_TAO
    row["beta_validators"] = len(positions or [])
    return row


async def wallet_balance_rows(
    client: Client, coldkeys: list[tuple[str, str]]
) -> list[dict[str, object]]:
    """Balance rows for many coldkeys in a few batched RPC calls at one block."""
    if not coldkeys:
        return []
    ss58s = list(dict.fromkeys(ss58 for _, ss58 in coldkeys))
    (free_by_addr, valuations), owed_by_addr = await asyncio.gather(
        fetch_coldkey_balances_and_valuations(client, coldkeys),
        fetch_root_basket_owed_for_coldkeys(client, ss58s),
    )
    rows: list[dict[str, object]] = []
    for name, ss58 in coldkeys:
        owed = owed_by_addr.get(ss58) or Balance.from_rao(0)
        rows.append(_wallet_balance_row(name, ss58, free_by_addr[ss58], valuations[ss58], owed))
    return rows


def filter_stakes(positions: list[StakePosition], netuid: Optional[int]) -> list[StakePosition]:
    if netuid is None:
        return positions
    return [position for position in positions if position.netuid == netuid]


def _stake_record(position: StakePosition, valuation: StakeValuation) -> dict[str, object]:
    """One stake position with its unit spelled out and its spot TAO value."""
    value = valuation.spot_value(position.stake)
    return {
        "netuid": position.netuid,
        "hotkey": position.hotkey,
        "stake": str(position.stake),
        "stake_amount": position.stake.amount,
        "stake_unit": "TAO" if position.netuid == 0 else f"alpha (netuid {position.netuid})",
        "value": str(value),
        "value_tao": value.tao,
        "registered": position.is_registered,
        "subnet_state": position.subnet_state.value if position.subnet_state is not None else None,
    }


async def position_uids(
    client: Client, positions: list[StakePosition]
) -> dict[tuple[int, str], int]:
    """UID per ``(netuid, hotkey)`` for registered positions, in one batched query.

    Positions whose hotkey is not registered on the subnet are skipped (they
    have no UID); everything else resolves against one block.
    """
    pairs = sorted({(p.netuid, p.hotkey) for p in positions if p.is_registered})
    if not pairs:
        return {}
    values = await client.query_batch(
        st.SubtensorModule.Uids, [[netuid, hotkey] for netuid, hotkey in pairs]
    )
    return {pair: int(value) for pair, value in zip(pairs, values) if value is not None}


async def wallet_overview_rows(
    client: Client,
    coldkeys: list[tuple[str, str]],
    netuid: Optional[int] = None,
) -> tuple[
    list[dict[str, object]],
    dict[str, StakeValuation],
    dict[str, tuple[dict, dict]],
    dict[tuple[int, str], int],
]:
    """Stake overview for many coldkeys in a few batched RPC calls at one block.

    Returns the JSON-shaped rows plus the underlying valuations (positions and
    spot prices), per-coldkey lock contexts (see :func:`coldkey_lock_context`),
    and the ``(netuid, hotkey) -> uid`` map for registered positions, for human
    renderings that need more than the flat records. Rows whose coldkey holds
    conviction locks carry the locked spot value and subnet count; their stake
    records carry the locked/free split via
    :func:`enrich_stake_records_with_locks`. Each row also carries accrued
    basket yield (``root_basket_owed``) and ``personal_yield`` (accrued /
    root staked — not APY).
    """
    if not coldkeys:
        return [], {}, {}, {}
    ss58s = [ss58 for _, ss58 in coldkeys]
    free_by_addr, valuations = await fetch_coldkey_balances_and_valuations(client, coldkeys)
    contexts, uids, owed_by_ss58 = await asyncio.gather(
        asyncio.gather(
            *[
                coldkey_lock_context(client, ss58, valuations[ss58].positions)
                for _, ss58 in coldkeys
            ]
        ),
        position_uids(
            client,
            [
                position
                for _, ss58 in coldkeys
                for position in filter_stakes(valuations[ss58].positions, netuid)
            ],
        ),
        fetch_root_basket_owed_for_coldkeys(client, ss58s),
    )
    lock_ctx = {ss58: ctx for (_, ss58), ctx in zip(coldkeys, contexts)}
    rows: list[dict[str, object]] = []
    for name, ss58 in coldkeys:
        staked = root_staked(valuations[ss58].positions)
        accrued = owed_by_ss58.get(ss58, Balance.from_rao(0))
        balance = _wallet_balance_row(name, ss58, free_by_addr[ss58], valuations[ss58], accrued)
        stakes = filter_stakes(valuations[ss58].positions, netuid)
        locks_by_netuid, availability_by_netuid = lock_ctx[ss58]
        locked_rows = [row for row in availability_by_netuid.values() if row["locked"].rao > 0]
        locked_value = Balance(
            sum(valuations[ss58].spot_value(row["locked"]).rao for row in locked_rows)
        )
        records = [
            {
                **_stake_record(position, valuations[ss58]),
                "uid": uids.get((position.netuid, position.hotkey)),
            }
            for position in stakes
        ]
        enrich_stake_records_with_locks(records, locks_by_netuid, availability_by_netuid)
        enrich_stake_records_with_root_yield(
            records, owed_by_ss58, {ss58: staked}, default_ss58=ss58
        )
        rows.append(
            {
                "wallet": name,
                "coldkey": ss58,
                "free": balance["free"],
                "free_tao": balance["free_tao"],
                "stake_value": balance["stake_value"],
                "stake_value_tao": balance["stake_value_tao"],
                "stake_value_basis": STAKE_VALUE_BASIS,
                "locked_value": locked_value,
                "locked_value_tao": locked_value.tao,
                "locked_subnets": len(locked_rows),
                "positions": len(stakes),
                "stakes": records,
                **root_yield_record(accrued, staked),
            }
        )
    return rows, valuations, lock_ctx, uids


async def wallet_registration_rows(
    client: Client,
    targets: list[tuple[str, str, list[tuple[str, str]]]],
    netuid: Optional[int] = None,
    *,
    view: Optional[Snapshot] = None,
) -> list[dict[str, object]]:
    """Every local hotkey and where it is registered, including zero-stake UIDs.

    ``targets`` is ``(wallet_name, coldkey_ss58, [(hotkey_name, hotkey_ss58)])``.
    Each wallet also picks up on-chain ``owned_hotkeys`` that are not on disk
    (no local name). When ``netuid`` is set, only that subnet is queried.
    ``view`` pins the reads to a caller's block (default: the current head).
    """
    if not targets:
        return []
    view = await client.at() if view is None else view
    owned_lists = await asyncio.gather(
        *[view.read("owned_hotkeys", coldkey_ss58=ss58) for _, ss58, _ in targets]
    )

    per_wallet: list[list[tuple[Optional[str], str, bool]]] = []
    seen_hotkeys: list[str] = []
    seen: set[str] = set()
    for (_, _, local_hotkeys), owned in zip(targets, owned_lists):
        by_ss58: dict[str, tuple[Optional[str], bool, str]] = {}
        for name, ss58 in local_hotkeys:
            account = await account_for_read(client, ss58)
            by_ss58[account] = (name, True, ss58)
        for ss58 in owned:
            by_ss58.setdefault(ss58, (None, False, ss58))
        entries = [(name, ss58, local) for name, local, ss58 in by_ss58.values()]
        entries.sort(
            key=lambda item: (
                not item[2],
                wallets.natural_name_key(item[0] or item[1]),
            )
        )
        per_wallet.append(entries)
        for _, ss58, _ in entries:
            if ss58 not in seen:
                seen.add(ss58)
                seen_hotkeys.append(ss58)

    if netuid is not None:
        uid_values = await asyncio.gather(
            *[view.read("uid", hotkey_ss58=hotkey, netuid=netuid) for hotkey in seen_hotkeys]
        )
        netuids_by_hotkey = {
            hotkey: [netuid] if uid is not None else []
            for hotkey, uid in zip(seen_hotkeys, uid_values)
        }
        uid_by_pair = {
            (netuid, hotkey): int(uid)
            for hotkey, uid in zip(seen_hotkeys, uid_values)
            if uid is not None
        }
    else:
        netuid_lists = await asyncio.gather(
            *[view.read("netuids_for_hotkey", hotkey_ss58=hotkey) for hotkey in seen_hotkeys]
        )
        netuids_by_hotkey = {
            hotkey: list(netuids) for hotkey, netuids in zip(seen_hotkeys, netuid_lists)
        }
        pairs = [(n, hotkey) for hotkey, netuids in netuids_by_hotkey.items() for n in netuids]
        uid_values = await asyncio.gather(
            *[view.read("uid", hotkey_ss58=hotkey, netuid=n) for n, hotkey in pairs]
        )
        uid_by_pair = {pair: int(uid) for pair, uid in zip(pairs, uid_values) if uid is not None}

    rows: list[dict[str, object]] = []
    for (name, coldkey, _), entries in zip(targets, per_wallet):
        hotkeys = []
        for hk_name, hotkey, local in entries:
            registrations = [
                {"netuid": n, "uid": uid_by_pair[(n, hotkey)]}
                for n in netuids_by_hotkey.get(hotkey, [])
                if (n, hotkey) in uid_by_pair
            ]
            hotkeys.append(
                {
                    "name": hk_name,
                    "hotkey": hotkey,
                    "local": local,
                    "registrations": registrations,
                }
            )
        rows.append({"wallet": name, "coldkey": coldkey, "hotkeys": hotkeys})
    return rows


NEURON_METRIC_FIELDS = (
    "active",
    "validator_permit",
    "stake",
    "stake_alpha",
    "emission",
    "emission_alpha",
    "incentive",
    "dividends",
    "last_update",
    "blocks_since_update",
)


def neuron_metrics(neuron: Optional[Neuron], netuid: int, block: int) -> dict[str, object]:
    """One UID's numbers for `btcli overview`; every field None when unknown.

    Stake and emission are alpha on ``netuid`` (emission is per tempo, the
    last epoch's payout). Incentive and dividends are fractions of 1.
    ``blocks_since_update`` is None for a UID whose ``last_update`` is 0.
    """
    if neuron is None:
        return dict.fromkeys(NEURON_METRIC_FIELDS)
    raw = neuron.raw
    emission = Balance(int(raw.get("emission") or 0), netuid, neuron.total_stake.symbol)
    return {
        "active": neuron.active,
        "validator_permit": neuron.validator_permit,
        "stake": neuron.total_stake,
        "stake_alpha": neuron.total_stake.amount,
        "emission": emission,
        "emission_alpha": emission.amount,
        "incentive": int(raw.get("incentive") or 0) / U16_MAX,
        "dividends": int(raw.get("dividends") or 0) / U16_MAX,
        "last_update": neuron.last_update,
        "blocks_since_update": block - neuron.last_update if neuron.last_update else None,
    }


async def wallet_neuron_rows(
    client: Client,
    targets: list[tuple[str, str, list[tuple[str, str]]]],
    netuid: Optional[int] = None,
) -> tuple[list[dict[str, Any]], int]:
    """`wallet_registration_rows` with each UID's `neuron_metrics`, at one block.

    The numbers come from one ``neurons`` read per subnet the hotkeys are
    registered on. A UID whose neuron record is missing, or names another
    hotkey, keeps its netuid and uid with None metrics rather than borrowing
    another neuron's numbers. Returns the rows and the block they describe.
    """
    view = await client.at()
    rows: list[dict[str, Any]] = await wallet_registration_rows(
        client, targets, netuid=netuid, view=view
    )
    netuids = sorted(
        {
            slot["netuid"]
            for row in rows
            for hotkey in row["hotkeys"]
            for slot in hotkey["registrations"]
        }
    )
    listed = await asyncio.gather(*[view.read("neurons", netuid=n) for n in netuids])
    by_uid = {(n, record.uid): record for n, records in zip(netuids, listed) for record in records}

    async def with_metrics(hotkey: dict[str, Any]) -> dict[str, Any]:
        account = await account_for_read(client, hotkey["hotkey"])
        registrations = []
        for slot in hotkey["registrations"]:
            found = by_uid.get((slot["netuid"], slot["uid"]))
            mine = found if found is not None and found.hotkey == account else None
            registrations.append({**slot, **neuron_metrics(mine, slot["netuid"], view.block)})
        return {**hotkey, "registrations": registrations}

    out = []
    for row in rows:
        hotkeys = [await with_metrics(hotkey) for hotkey in row["hotkeys"]]
        out.append({**row, "hotkeys": hotkeys})
    return out, view.block


def _delegation_record(delegation, valuation: StakeValuation) -> dict[str, object]:
    """One nomination with its unit spelled out and its spot TAO value."""
    netuid = delegation.netuid
    value = valuation.spot_value(delegation.stake)
    return {
        "netuid": netuid,
        "delegate_hotkey": delegation.delegate.hotkey,
        "take": delegation.delegate.take,
        "stake": str(delegation.stake),
        "stake_amount": delegation.stake.amount,
        "stake_unit": "TAO" if netuid == 0 else f"alpha (netuid {netuid})",
        "value": str(value),
        "value_tao": value.tao,
    }


async def _basket_records(client: Client, rows: list) -> list[dict[str, object]]:
    """Per-validator beta holdings enriched with each fund's summary.

    ``rows`` is the raw ``get_root_basket_positions`` output:
    ``(hotkey, beta_raw, payout_rao)`` per validator the coldkey holds beta on.
    """
    positions = [(str(hotkey), int(beta), int(payout)) for hotkey, beta, payout in rows or []]
    if not positions:
        return []
    summaries = await asyncio.gather(
        *[client.read("validator_basket_summary", hotkey_ss58=hotkey) for hotkey, _, _ in positions]
    )
    records: list[dict[str, object]] = []
    for (hotkey, beta_raw, payout), summary in zip(positions, summaries):
        total_raw = int(summary.get("beta_total_raw") or 0)
        claimable = Balance.from_rao(payout)
        records.append(
            {
                "hotkey": hotkey,
                "beta_raw": beta_raw,
                "beta": beta_raw / RAO_PER_TAO,
                "claimable": claimable,
                "claimable_tao": claimable.tao,
                # τ per beta token (par 1.0 at fund inception).
                "beta_price_tao": float(summary.get("beta_price_tao") or 0.0),
                "fund_share": beta_raw / total_raw if total_raw else 0.0,
                "fund_nav": summary.get("nav_tao"),
                "lifetime_return": summary.get("lifetime_return"),
            }
        )
    records.sort(key=lambda record: -record["claimable_tao"])
    return records


async def wallet_inspect_data(
    client: Client, name: str, coldkey_ss58: str
) -> tuple[dict[str, object], StakeValuation]:
    """Detailed wallet view in one connection with parallel reads.

    Returns the JSON-shaped record plus the underlying valuation (positions and
    spot prices) for human renderings that need more than the flat records.
    """
    receiving_address = coldkey_ss58
    coldkey_ss58 = await account_for_read(client, coldkey_ss58)
    valuation, delegated, identity, owed_by_ss58, basket_rows = await asyncio.gather(
        client.read("stake_value_for_coldkey", coldkey_ss58=coldkey_ss58),
        client.read("delegated", coldkey_ss58=coldkey_ss58),
        client.read("identity", coldkey_ss58=coldkey_ss58),
        fetch_root_basket_owed_for_coldkeys(client, [coldkey_ss58]),
        client.runtime(api.BetaBasketRuntimeApi.get_root_basket_positions, [coldkey_ss58]),
    )
    free, baskets = await asyncio.gather(
        client.balances.get(coldkey_ss58, block=valuation.block),
        _basket_records(client, basket_rows),
    )
    staked = root_staked(valuation.positions)
    accrued = owed_by_ss58.get(coldkey_ss58, Balance.from_rao(0))
    balance = _wallet_balance_row(name, receiving_address, free, valuation, accrued)
    balance["beta_tokens"] = sum(record["beta"] for record in baskets)
    balance["beta_validators"] = len(baskets)
    yield_fields = root_yield_record(accrued, staked)
    stakes = [_stake_record(position, valuation) for position in valuation.positions]
    enrich_stake_records_with_root_yield(
        stakes, owed_by_ss58, {coldkey_ss58: staked}, default_ss58=coldkey_ss58
    )
    balance.update(yield_fields)
    data = {
        "balance": balance,
        "stakes": stakes,
        "delegations": [_delegation_record(d, valuation) for d in delegated],
        "baskets": baskets,
        "identity": identity,
        **yield_fields,
    }
    return data, valuation
