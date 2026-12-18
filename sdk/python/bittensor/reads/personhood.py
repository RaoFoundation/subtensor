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


def _tao_balance(view, value: Any) -> Balance:
    if isinstance(value, dict):
        value = value.get("amount") if "amount" in value else value.get("value")
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ValueError(f"malformed attestation deposit: {value!r}")
    return view.balance(value, 0)


def _decode_attestation(
    view, attester: str, coldkey: str, raw: Any, block_number: int
) -> Optional[Attestation]:
    if raw is None:
        return None
    if not isinstance(raw, dict) or not {"person_id", "expires_at", "deposit"} <= raw.keys():
        raise ValueError(f"malformed attestation record: {raw!r}")
    expires_raw = raw["expires_at"]
    if expires_raw is None:
        expires_at = None
    elif isinstance(expires_raw, bool) or not isinstance(expires_raw, int) or expires_raw < 0:
        raise ValueError(f"malformed attestation expires_at: {expires_raw!r}")
    else:
        expires_at = expires_raw
    valid = expires_at is None or expires_at >= block_number
    return Attestation(
        attester=attester,
        coldkey=coldkey,
        person_id=_hex32(raw["person_id"]),
        expires_at=expires_at,
        valid=valid,
        deposit=_tao_balance(view, raw["deposit"]),
    )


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
    returned row carries ``uid``, ``hotkey``, ``coldkey``, ``attester``,
    ``valid``, ``person_id`` (``None`` when unattested), ``expires_at``, and
    ``deposit``.
    """
    view = await view.at()
    subnet_neurons = await _neurons.neurons(view, netuid, lite=True)
    if not subnet_neurons:
        return []
    distinct_coldkeys = list(dict.fromkeys(n.coldkey for n in subnet_neurons))
    raw_rows = await view.query_batch(
        st.Personhood.Attestations, [[attester_ss58, ck] for ck in distinct_coldkeys]
    )
    by_coldkey = {
        ck: _decode_attestation(view, attester_ss58, ck, raw, view.block)
        for ck, raw in zip(distinct_coldkeys, raw_rows)
    }
    out: list[dict] = []
    for neuron in subnet_neurons:
        record = by_coldkey.get(neuron.coldkey)
        out.append(
            {
                "uid": neuron.uid,
                "hotkey": neuron.hotkey,
                "coldkey": neuron.coldkey,
                "attester": attester_ss58,
                "valid": record.valid if record is not None else False,
                "person_id": record.person_id if record is not None else None,
                "expires_at": record.expires_at if record is not None else None,
                "deposit": record.deposit if record is not None else None,
            }
        )
    return out
