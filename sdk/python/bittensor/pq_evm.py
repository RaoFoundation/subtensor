"""PQ EVM bindings and transport framing; cryptography lives in bittensor-core."""

from __future__ import annotations

from hashlib import blake2b
from pathlib import Path
from typing import Any

from . import wallets
from .pq_migration import PqMigrationSigner


def wallet_keyfile(wallet_path: str, name: str) -> Path:
    return Path(wallets.open_wallet(name=name, path=wallet_path).coldkey_file.path)


def compact_length(length: int) -> bytes:
    """SCALE Vec<u8> framing used by an unsigned v4 extrinsic."""
    if length < 0:
        raise ValueError("negative length")
    if length < 1 << 6:
        return bytes([length << 2])
    if length < 1 << 14:
        return ((length << 2) | 1).to_bytes(2, "little")
    if length < 1 << 30:
        return ((length << 2) | 2).to_bytes(4, "little")
    raw = length.to_bytes(16, "little").rstrip(b"\0")
    size = max(4, len(raw))
    return bytes([((size - 4) << 2) | 3]) + raw[:size]


def encode_unsigned_extrinsic(call_data: bytes) -> bytes:
    body = b"\x04" + call_data
    return compact_length(len(body)) + body


def pq_public(binding: Any) -> bytes:
    if binding is None:
        return b""
    public = binding.get("public") if isinstance(binding, dict) else None
    if public is None:
        raise ValueError("unexpected PQ binding response")
    if isinstance(public, str):
        return bytes.fromhex(public.removeprefix("0x"))
    return bytes(public)


async def submit_pq_call(
    client: Any,
    call: Any,
    signer: PqMigrationSigner,
    *,
    finalize: bool = True,
    shielded: bool = False,
):
    return await client.submit_call(
        call,
        signer,
        shielded=shielded,
        wait_for_inclusion=True,
        wait_for_finalization=finalize,
    )


def evm_execution_succeeded(result: Any) -> bool:
    """An included Frontier call can still revert; inspect its execution event."""
    for entry in result.events:
        event = entry.get("event", entry)
        if event.get("module_id") == "EVM" and event.get("event_id") == "ExecutedFailed":
            return False
    return any(
        (event.get("module_id"), event.get("event_id")) == ("EVM", "Executed")
        for event in (entry.get("event", entry) for entry in result.events)
    )


async def submit_unsigned(client: Any, call: Any, *, finalize: bool = True):
    raw = client._substrate.raw
    data = encode_unsigned_extrinsic(call.data)
    extrinsic_hash = "0x" + blake2b(data, digest_size=32).hexdigest()
    # The raw transport already implements author_submitAndWatchExtrinsic and
    # decodes dispatch errors; SignedExtrinsic is also its bare-byte container.
    from ._transport.contract import SignedExtrinsic

    report = await raw.submit_extrinsic(
        SignedExtrinsic(data=data, extrinsic_hash=extrinsic_hash),
        wait_for_inclusion=True,
        wait_for_finalization=finalize,
    )
    return client._substrate._result_from_report(report, True)
