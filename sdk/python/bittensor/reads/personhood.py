"""Proof-of-personhood attestation reads."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Optional

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_utils import function_signature_to_4byte_selector

from .._generated import runtime_apis as api
from .._generated import storage as st
from ..balance import Balance
from ..evm.addresses import is_h160, ss58_to_pubkey
from . import neurons as _neurons
from .base import read

# Multicall3 puts many questions in one call. Same address on mainnet and testnet.
_MULTICALL3 = "0xcA11bde05977b3631167028862bE2a173976CA11"
_ZERO_ADDRESS = "0x" + "00" * 20
_AGGREGATE3 = function_signature_to_4byte_selector("aggregate3((address,bool,bytes)[])")
_PERSON_OF = function_signature_to_4byte_selector("personOf(bytes32)")
_COLDKEYS_PER_CALL = 256
_GAS_PER_CALL = 50_000_000


@dataclass
class Attestation:
    """One proof-of-personhood attestation for ``(attester, coldkey)``.

    ``attester`` is the account that wrote the row, or the ``0x`` address of a
    provider contract. A contract applies its own end dates and holds no deposit,
    so there ``expires_at`` and ``deposit`` are None: the answer is for the block
    read, and None does not mean "no expiry".
    """

    attester: str
    coldkey: str
    person_id: str
    expires_at: Optional[int]
    valid: bool
    deposit: Optional[Balance]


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


def _is_contract(attester: Any) -> bool:
    """Whether the provider is given as a contract's 0x address, not as an account."""
    return isinstance(attester, str) and is_h160(attester)


def _account_id(coldkey: Any) -> bytes:
    """A coldkey's 32-byte account id, from any form the storage reads take."""
    if isinstance(coldkey, str) and not coldkey.startswith("0x"):
        coldkey = ss58_to_pubkey(coldkey)
    try:
        return bytes.fromhex(_hex32(coldkey)[2:])
    except ValueError as err:
        raise ValueError(f"malformed coldkey: {coldkey!r}") from err


def _u256(value: int) -> list[int]:
    """``U256`` in the shape the codec encodes: four 64-bit limbs, lowest first."""
    return [(value >> shift) & (2**64 - 1) for shift in (0, 64, 128, 192)]


def _output_bytes(value: Any) -> bytes:
    """EVM output from the codec, which returns text for valid UTF-8 and 0x-hex otherwise."""
    if isinstance(value, str):
        return bytes.fromhex(value[2:]) if value.startswith("0x") else value.encode()
    return bytes(value)


async def _ask_contract(
    view, contract: str, coldkeys: list[str]
) -> dict[str, Optional[Attestation]]:
    """Ask a provider contract ``personOf(bytes32)`` for each coldkey, at the view's block.

    32 zero bytes mean not linked. A failed call or any other output raises, so a
    broken read is never taken for a coldkey without a person.
    """
    out: dict[str, Optional[Attestation]] = {}
    for start in range(0, len(coldkeys), _COLDKEYS_PER_CALL):
        batch = coldkeys[start : start + _COLDKEYS_PER_CALL]
        questions = [(contract, True, _PERSON_OF + _account_id(ck)) for ck in batch]
        data = _AGGREGATE3 + abi_encode(["(address,bool,bytes)[]"], [questions])
        result = await view.runtime(
            api.EthereumRuntimeRPCApi.call,
            [
                _ZERO_ADDRESS,  # from
                _MULTICALL3,  # to
                "0x" + data.hex(),
                _u256(0),  # value
                _u256(_GAS_PER_CALL),
                None,  # max_fee_per_gas
                None,  # max_priority_fee_per_gas
                None,  # nonce
                False,  # estimate
                None,  # access_list
                None,  # authorization_list
            ],
        )
        done = result.get("Ok") if isinstance(result, dict) else None
        if not done or "Succeed" not in done["exit_reason"]:
            raise ValueError(f"the call to provider contract {contract} failed: {result!r}")
        output = _output_bytes(done["value"])
        if not output:
            raise ValueError(f"this network has no Multicall3 at {_MULTICALL3}")
        (answers,) = abi_decode(["(bool,bytes)[]"], output)
        for ck, (ok, answer) in zip(batch, answers, strict=True):
            if not ok or len(answer) != 32:
                raise ValueError(f"provider contract {contract} did not answer personOf for {ck}")
            out[ck] = (
                Attestation(
                    attester=contract,
                    coldkey=ck,
                    person_id="0x" + answer.hex(),
                    expires_at=None,
                    valid=True,
                    deposit=None,
                )
                if any(answer)
                else None
            )
    return out


async def _fetch_attestations(
    view, attester_ss58: str, coldkeys: list[str]
) -> dict[str, Optional[Attestation]]:
    distinct_coldkeys = list(dict.fromkeys(coldkeys))
    if not distinct_coldkeys:
        return {}
    if _is_contract(attester_ss58):
        return await _ask_contract(view, attester_ss58, distinct_coldkeys)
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
        "attester_ss58": "Attester account whose namespace to query, or the 0x address of a "
        "provider contract to ask.",
        "coldkey_ss58": "Coldkey whose attestation to inspect.",
    },
)
async def attestation(view, attester_ss58: str, coldkey_ss58: str) -> Optional[Attestation]:
    """The proof-of-personhood attestation for ``(attester, coldkey)``, or None.

    Pins the read to a single block so ``valid`` reflects inclusive expiry
    (``expires_at is None or expires_at >= block``) at the exact block read.
    With the ``0x`` address of a provider contract, asks its ``personOf`` at that
    block instead of reading a row.
    """
    view = await view.at()
    if _is_contract(attester_ss58):
        return (await _ask_contract(view, attester_ss58, [coldkey_ss58]))[coldkey_ss58]
    raw = await view.query(st.Personhood.Attestations, [attester_ss58, coldkey_ss58])
    return _decode_attestation(view, attester_ss58, coldkey_ss58, raw, view.block)


@read(
    "attestations_for_coldkeys",
    {"attester_ss58": "string", "coldkey_ss58s": "array"},
    category="Identity & commitments",
    param_docs={
        "attester_ss58": "Attester account whose namespace to query, or the 0x address of a "
        "provider contract to ask.",
        "coldkey_ss58s": "Coldkeys to resolve.",
    },
)
async def attestations_for_coldkeys(
    view, attester_ss58: str, coldkey_ss58s: list[str]
) -> dict[str, Optional[Attestation]]:
    """Personhood attestations for many coldkeys under one attester, batched at one block.

    Intended for validators that already hold ``metagraph.coldkeys``: deduplicates
    the coldkey list, pins one block, and fetches every row in a single
    ``query_batch`` round-trip without re-fetching the subnet metagraph.
    With the ``0x`` address of a provider contract, asks its ``personOf`` for the
    same coldkeys at that block, up to 256 in one call, and raises if it does not
    answer.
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
    spot expired rows holding reclaimable deposits. A provider contract has no
    rows to list, so its ``0x`` address is refused.
    """
    if _is_contract(attester_ss58):
        raise ValueError(
            f"{attester_ss58} is a contract and has no rows to list; ask it about "
            "coldkeys you know with attestations_for_coldkeys"
        )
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
        "attester_ss58": "Attester account whose attestations to resolve, or the 0x address of "
        "a provider contract to ask.",
    },
)
async def subnet_personhood(view, netuid: int, attester_ss58: str) -> list[dict]:
    """Personhood attestations for every neuron on a subnet, batched at one block.

    Reads the subnet's neurons and fetches ``Personhood.Attestations`` for all
    distinct coldkeys in a single block-pinned ``query_batch`` round-trip. Each
    returned row carries ``uid``, ``hotkey``, ``coldkey``, ``valid``,
    ``person_id`` (``None`` when unattested), and ``expires_at``.
    With the ``0x`` address of a provider contract, asks its ``personOf`` for the
    same coldkeys at that block instead, up to 256 in one call. ``expires_at`` is
    then always ``None``, because the contract applies its own end dates.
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
