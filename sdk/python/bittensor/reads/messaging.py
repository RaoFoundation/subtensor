"""On-chain account messaging reads (spaces, signer delegation, byte budgets, PostRule)."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Optional

from .._generated import storage as st
from .base import read, utf8_text


def _as_hex32(value: Any) -> str:
    if isinstance(value, str):
        return value if value.startswith("0x") else "0x" + value
    if isinstance(value, (bytes, bytearray)):
        return "0x" + bytes(value).hex()
    if isinstance(value, (list, tuple)):
        return "0x" + bytes(value).hex()
    raise ValueError(f"expected 32-byte value, got {type(value).__name__}")


@dataclass(frozen=True)
class MessagingChannelInfo:
    """One public channel inside a messaging space."""

    id: int
    name: str
    post: Any


@dataclass(frozen=True)
class MessagingSpaceInfo:
    """Summary of one live public messaging space returned by ``MessagingRuntimeApi``."""

    netuid: Optional[int]
    id: str  # 0x-prefixed 32-byte hex space_id
    owner: Optional[str]  # SS58 address
    channels: list[MessagingChannelInfo]
    moderators: list[str]


@read(
    "messaging_spaces",
    {},
    category="Identity & commitments",
)
async def messaging_spaces(view) -> list[MessagingSpaceInfo]:
    """All live public messaging spaces (general + every active non-root subnet)."""
    rows = await view.runtime(st.Item("MessagingRuntimeApi", "messaging_spaces"), [])
    out: list[MessagingSpaceInfo] = []
    for row in rows or []:
        channels = [
            MessagingChannelInfo(
                id=int(ch["id"]),
                name=utf8_text(ch["name"]),
                post=ch["post"],
            )
            for ch in row.get("channels") or []
        ]
        netuid = row.get("netuid")
        owner = row.get("owner")
        out.append(
            MessagingSpaceInfo(
                netuid=int(netuid) if netuid is not None else None,
                id=_as_hex32(row["id"]),
                owner=str(owner) if owner is not None else None,
                channels=channels,
                moderators=[str(m) for m in row.get("moderators") or []],
            )
        )
    return out


@read(
    "messaging_can_sign",
    {"author_ss58": "string", "signer_ss58": "string"},
    category="Identity & commitments",
    param_docs={
        "author_ss58": "Account SS58 address claiming authorship.",
        "signer_ss58": "Key SS58 address signing the statement.",
    },
)
async def messaging_can_sign(view, author_ss58: str, signer_ss58: str) -> bool:
    """Whether signer may sign messaging statements on behalf of author."""
    if author_ss58 == signer_ss58:
        return True
    value = await view.runtime(
        st.Item("MessagingRuntimeApi", "messaging_can_sign"), [author_ss58, signer_ss58]
    )
    return bool(value)


@read(
    "messaging_budget",
    {"account_ss58": "string"},
    category="Identity & commitments",
    param_docs={"account_ss58": "Account SS58 address whose byte quota to read."},
)
async def messaging_budget(view, account_ss58: str) -> int:
    """In-window statement-store byte quota for an account."""
    value = await view.runtime(st.Item("MessagingRuntimeApi", "messaging_budget"), [account_ss58])
    return int(value or 0)


@read(
    "messaging_can_post",
    {"account_ss58": "string", "netuid": "integer", "channel_id": "integer"},
    category="Identity & commitments",
    param_docs={
        "account_ss58": "Account SS58 address to check.",
        "netuid": "Subnet netuid, or None for the general space.",
        "channel_id": "Public channel ID (default 0).",
    },
)
async def messaging_can_post(
    view,
    account_ss58: str,
    netuid: Optional[int] = None,
    channel_id: int = 0,
) -> bool:
    """Whether an account satisfies a public channel's PostRule."""
    value = await view.runtime(
        st.Item("MessagingRuntimeApi", "messaging_can_post"),
        [account_ss58, netuid, int(channel_id)],
    )
    return bool(value)
