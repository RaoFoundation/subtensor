"""Proof-of-personhood attestation reads."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Optional

from .._generated import storage as st
from ..balance import Balance
from . import neurons as _neurons
from .base import read


@dataclass
class Attestation:
    """One on-chain proof-of-personhood attestation for ``(attester, coldkey)``."""

    attester: str
    coldkey: str
    person_id: str
    expires_at: Optional[int]
    valid: bool
    deposit: Balance


def _hex32(value: Any) -> str:
    if isinstance(value, (bytes, bytearray)):
        raw = bytes(value)
    elif isinstance(value, str):
        text = value.strip()
        if text.startswith(("0x", "0X")):
            text = text[2:]
        try:
            raw = bytes.fromhex(text)
        except ValueError as err:
            raise ValueError(f"malformed person_id hex: {value!r}") from err
    else:
        raise ValueError(f"malformed person_id value: {value!r}")
    if len(raw) != 32:
        raise ValueError(f"person_id must be 32 bytes, got {len(raw)}")
    return "0x" + raw.hex()


def _deposit_rao(value: Any) -> int:
    if isinstance(value, dict):
        value = value.get("amount") if "amount" in value else value.get("value")
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ValueError(f"malformed attestation deposit: {value!r}")
    return value


def parse_stored_attestation(raw: Any) -> tuple[str, Optional[int], int]:
    """Validate a non-None raw ``Personhood.Attestations`` row."""
    if not isinstance(raw, dict) or not {"person_id", "expires_at", "deposit"} <= raw.keys():
        raise ValueError(f"malformed attestation record: {raw!r}")
    expires_raw = raw["expires_at"]
    if expires_raw is None:
        expires_at = None
    elif isinstance(expires_raw, bool) or not isinstance(expires_raw, int) or expires_raw < 0:
        raise ValueError(f"malformed attestation expires_at: {expires_raw!r}")
    else:
        expires_at = expires_raw
    return _hex32(raw["person_id"]), expires_at, _deposit_rao(raw["deposit"])


def _decode_attestation(
    view, attester: str, coldkey: str, raw: Any, block_number: int
) -> Optional[Attestation]:
    if raw is None:
        return None
    person_id, expires_at, deposit_rao = parse_stored_attestation(raw)
    valid = expires_at is None or expires_at >= block_number
    return Attestation(
        attester=attester,
        coldkey=coldkey,
        person_id=person_id,
        expires_at=expires_at,
        valid=valid,
        deposit=view.balance(deposit_rao, 0),
    )


async def _fetch_attestations(
    view, attester_ss58: str, coldkeys: list[str]
) -> dict[str, Optional[Attestation]]:
    distinct_coldkeys = list(dict.fromkeys(coldkeys))
    if not distinct_coldkeys:
        return {}
    raw_rows = await view.query_batch(
        st.Personhood.Attestations, [[attester_ss58, ck] for ck in distinct_coldkeys]
    )
    return {
        ck: _decode_attestation(view, attester_ss58, ck, raw, view.block)
        for ck, raw in zip(distinct_coldkeys, raw_rows)
    }


@read(
    "attestation",
    {"attester_ss58": "string", "coldkey_ss58": "string"},
    category="Identity & commitments",
    param_docs={
        "attester_ss58": "Attester account whose namespace to query.",
        "coldkey_ss58": "Coldkey whose attestation to inspect.",
    },
)
async def attestation(view, attester_ss58: str, coldkey_ss58: str) -> Optional[Attestation]:
    """The proof-of-personhood attestation for ``(attester, coldkey)``, or None.

    Pins the read to a single block so ``valid`` reflects inclusive expiry
    (``expires_at is None or expires_at >= block``) at the exact block read.
    """
    view = await view.at()
    raw = await view.query(st.Personhood.Attestations, [attester_ss58, coldkey_ss58])
    return _decode_attestation(view, attester_ss58, coldkey_ss58, raw, view.block)


@read(
    "attestations_for_coldkeys",
    {"attester_ss58": "string", "coldkey_ss58s": "array"},
    category="Identity & commitments",
    param_docs={
        "attester_ss58": "Attester account whose namespace to query.",
        "coldkey_ss58s": "Coldkeys to resolve in a single batched storage RPC.",
    },
)
async def attestations_for_coldkeys(
    view, attester_ss58: str, coldkey_ss58s: list[str]
) -> dict[str, Optional[Attestation]]:
    """Personhood attestations for many coldkeys under one attester in one batched RPC.

    Intended for validators that already hold ``metagraph.coldkeys``: deduplicates
    the coldkey list, pins one block, and fetches every row in a single
    ``query_batch`` round-trip without re-fetching the subnet metagraph.
    """
    if not coldkey_ss58s:
        return {}
    view = await view.at()
    return await _fetch_attestations(view, attester_ss58, coldkey_ss58s)


@read(
    "attester_attestations",
    {"attester_ss58": "string"},
    category="Identity & commitments",
    param_docs={
        "attester_ss58": "Attester account whose attested coldkeys to list.",
    },
)
async def attester_attestations(view, attester_ss58: str) -> list[dict]:
    """Every coldkey currently attested by an attester (active first, then expired).

    Scans ``Personhood.Attestations`` under the ``attester_ss58`` prefix at a
    pinned block so operators and auditors can inspect active attestations and
    spot expired rows holding reclaimable deposits.
    """
    view = await view.at()
    rows = await view.query_map(st.Personhood.Attestations, [attester_ss58])
    records: list[dict] = []
    for key, raw in rows:
        coldkey = str(key[0]) if isinstance(key, (list, tuple)) else str(key)
        att = _decode_attestation(view, attester_ss58, coldkey, raw, view.block)
        if att is None:
            continue
        records.append(
            {
                "coldkey": att.coldkey,
                "valid": att.valid,
                "person_id": att.person_id,
                "expires_at": att.expires_at,
                "deposit": att.deposit,
            }
        )
    records.sort(key=lambda r: (not r["valid"], r["coldkey"]))
    return records


@read(
    "subnet_personhood",
    {"netuid": "integer", "attester_ss58": "string"},
    category="Identity & commitments",
    param_docs={
        "netuid": "Subnet whose registered neurons to inspect.",
        "attester_ss58": "Attester account whose attestations to resolve.",
    },
)
async def subnet_personhood(view, netuid: int, attester_ss58: str) -> list[dict]:
    """Personhood attestations for every neuron on a subnet in one batched storage RPC.

    Reads the subnet's neurons and fetches ``Personhood.Attestations`` for all
    distinct coldkeys in a single block-pinned ``query_batch`` round-trip. Each
    returned row carries ``uid``, ``hotkey``, ``coldkey``, ``valid``,
    ``person_id`` (``None`` when unattested), and ``expires_at``.
    """
    view = await view.at()
    subnet_neurons = await _neurons.neurons(view, netuid, lite=True)
    if not subnet_neurons:
        return []
    by_coldkey = await _fetch_attestations(view, attester_ss58, [n.coldkey for n in subnet_neurons])
    out: list[dict] = []
    for neuron in subnet_neurons:
        record = by_coldkey.get(neuron.coldkey)
        out.append(
            {
                "uid": neuron.uid,
                "hotkey": neuron.hotkey,
                "coldkey": neuron.coldkey,
                "valid": record.valid if record is not None else False,
                "person_id": record.person_id if record is not None else None,
                "expires_at": record.expires_at if record is not None else None,
            }
        )
    return out
