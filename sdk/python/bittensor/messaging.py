"""Chain-gated off-chain account messaging client (public spaces, moderation, and zero-setup DMs).

Statements are signed directly by the account's Bittensor keypair (``sr25519`` or ``ed25519``) or
by a zero-delay ``ProxyType::Messaging`` delegate. Direct messages use universal zero-setup
Ristretto255/X25519 ECDH + XChaCha20-Poly1305 in ``bittensor_core`` so private keys never leave
Rust memory and senders need neither recipient setup nor key-scheme knowledge.
"""

from __future__ import annotations

import json
import time
from dataclasses import dataclass
from typing import Any, AsyncIterator, Awaitable, Callable, Optional, Sequence, Union

import bittensor_core as _core

from .intents.messaging import SetMessagingSpace
from .intents.proxy import AddProxy, RemoveProxy
from .reads.messaging import MessagingChannelInfo, MessagingSpaceInfo
from .reads.messaging import messaging_budget as _read_budget
from .reads.messaging import messaging_can_post as _read_can_post
from .reads.messaging import messaging_can_sign as _read_can_sign
from .reads.messaging import messaging_spaces as _read_spaces
from .result import BittensorError, ExtrinsicResult
from .sp_core import ss58_decode, ss58_encode

BytesLike = Union[str, bytes, bytearray]
SpaceRef = Union[BytesLike, int, None]

_U64_MAX = (1 << 64) - 1
_ZERO_HASH_HEX = "0x" + "00" * 32
_MAX_HASH_HEX = "0x" + "ff" * 32

_REFUSAL_HINTS: dict[str, str] = {
    "unauthorized": (
        "account lacks authority: verify stake or neuron registration, "
        "PostRule (client.messaging.can_post), ProxyType::Messaging delegation when "
        "author != signer, ban status, and moderator status for moderation actions"
    ),
    "rateLimited": (
        "per-author token bucket or byte quota reached; wait for refill or stake more TAO"
    ),
    "outOfWindow": "statement time_ms is outside the node's accepted clock window",
    "superseded": "a newer statement with a higher (time_ms, hash) already occupies this slot",
    "removed": "this statement was removed by a moderator",
}


class MessagingError(BittensorError):
    """Error raised by the messaging cryptographic bridge or protocol layer."""

    def __init__(
        self,
        message: str,
        *,
        kind: str = "messaging",
        status: Optional[str] = None,
        reason: Optional[str] = None,
        statement_id: Optional[str] = None,
    ):
        super().__init__(message)
        self.kind = kind
        self.status = status
        self.reason = reason
        self.statement_id = statement_id


def _check_submit(result: SubmitResult, statement_id: str, check: bool) -> None:
    if not check or result.ok:
        return
    reason = result.reason or result.status
    hint = _REFUSAL_HINTS.get(reason)
    detail = f" ({hint})" if hint else ""
    raise MessagingError(
        f"statement {result.status}: {reason}{detail}",
        kind=reason,
        status=result.status,
        reason=result.reason,
        statement_id=statement_id,
    )


def _resolve_keypair(signer: Any, *, use_hotkey: bool = False) -> Any:
    if isinstance(signer, _core.Keypair):
        return signer
    if use_hotkey and hasattr(signer, "hotkey"):
        kp = signer.hotkey
    elif hasattr(signer, "coldkey"):
        kp = signer.coldkey
    elif hasattr(signer, "keypair"):
        kp = signer.keypair
    else:
        raise TypeError(f"signer must be a Wallet or Keypair (got {type(signer).__name__})")
    if not isinstance(kp, _core.Keypair):
        raise TypeError(f"resolved signer is not a Keypair (got {type(kp).__name__})")
    return kp


def _call_core(operation: str, payload: dict[str, Any], signer: Any = None) -> dict[str, Any]:
    raw = _core.messaging_call(operation, json.dumps(payload), signer)
    decoded = json.loads(raw)
    if "error" in decoded:
        err = decoded["error"]
        raise MessagingError(
            str(err.get("message", "messaging operation failed")),
            kind=str(err.get("kind", "messaging")),
        )
    return decoded["value"]


def _now_ms() -> int:
    return int(time.time() * 1000)


def _to_hex(value: BytesLike, *, expected_len: Optional[int] = None, label: str = "bytes") -> str:
    if isinstance(value, str):
        try:
            raw = bytes.fromhex(value.removeprefix("0x"))
        except ValueError as exc:
            raise ValueError(f"{label} must be valid hex: {exc}") from None
    elif isinstance(value, (bytes, bytearray)):
        raw = bytes(value)
    else:
        raise TypeError(f"{label} must be a hex str or bytes (got {type(value).__name__})")
    if expected_len is not None and len(raw) != expected_len:
        raise ValueError(f"{label} must be {expected_len} bytes (got {len(raw)})")
    return "0x" + raw.hex()


def _payload_hex(data: Union[str, bytes, bytearray]) -> str:
    if isinstance(data, str):
        return "0x" + data.encode("utf-8").hex()
    if isinstance(data, (bytes, bytearray)):
        return "0x" + bytes(data).hex()
    raise TypeError(f"message data must be str or bytes (got {type(data).__name__})")


def _from_hex(value: str) -> bytes:
    return bytes.fromhex(value.removeprefix("0x"))


def _account_hex(account: BytesLike) -> str:
    if isinstance(account, (bytes, bytearray)):
        if len(account) != 32:
            raise ValueError(f"account must be 32 bytes (got {len(account)})")
        return "0x" + bytes(account).hex()
    text = str(account).strip()
    if text.startswith("0x") and len(text) == 66:
        return "0x" + bytes.fromhex(text[2:]).hex()
    if len(text) == 64:
        try:
            return "0x" + bytes.fromhex(text).hex()
        except ValueError:
            pass
    pub = bytes(ss58_decode(text))
    if len(pub) != 32:
        raise ValueError(f"invalid SS58 account {account!r}")
    return "0x" + pub.hex()


def _account_ss58(account: BytesLike, ss58_format: int = 42) -> str:
    if isinstance(account, str):
        text = account.strip()
        if not text.startswith("0x") and len(text) != 64:
            ss58_decode(text)
            return text
    return ss58_encode(_from_hex(_account_hex(account)), ss58_format)


def _normalize_authors(authors: Union[BytesLike, Sequence[BytesLike]]) -> list[str]:
    if isinstance(authors, (str, bytes, bytearray)):
        return [_account_hex(authors)]
    return [_account_hex(a) for a in authors]


def _resolve_before(
    before: Optional[tuple[int, BytesLike]] = None,
    cursor: Optional[tuple[int, BytesLike]] = None,
    until: Optional[int] = None,
) -> Optional[tuple[int, str]]:
    if before is not None and cursor is not None:
        raise ValueError("pass either 'cursor' or 'before', not both")
    raw = cursor if cursor is not None else before
    explicit = (
        (int(raw[0]), _to_hex(raw[1], expected_len=32, label="cursor_id"))
        if raw is not None
        else None
    )
    if until is None:
        return explicit
    u = int(until)
    until_bound = (_U64_MAX, _MAX_HASH_HEX) if u >= _U64_MAX else (u + 1, _ZERO_HASH_HEX)
    return until_bound if explicit is None else min(explicit, until_bound)


def _format_mod_action_out(action: dict[str, Any]) -> dict[str, Any]:
    if action.get("kind") == "ban" and "account" in action:
        return {**action, "account": _account_ss58(action["account"])}
    return action


# --- Scope & Filter builders --------------------------------------------------


def scope_public(space_id: BytesLike, channel_id: int = 0) -> dict[str, Any]:
    return {
        "kind": "public",
        "space": _to_hex(space_id, expected_len=32, label="space_id"),
        "channelId": int(channel_id),
    }


def scope_moderation(space_id: BytesLike) -> dict[str, Any]:
    return {
        "kind": "moderation",
        "space": _to_hex(space_id, expected_len=32, label="space_id"),
    }


def scope_private(topic: BytesLike) -> dict[str, Any]:
    return {
        "kind": "private",
        "topic": _to_hex(topic, expected_len=32, label="topic"),
    }


def filter_ids(ids: Sequence[BytesLike]) -> dict[str, Any]:
    return {
        "type": "ids",
        "ids": [_to_hex(h, expected_len=32, label="id") for h in ids],
    }


def filter_scopes(
    scopes: Sequence[dict[str, Any]],
    *,
    authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
    since: Optional[int] = None,
    until: Optional[int] = None,
    before: Optional[tuple[int, BytesLike]] = None,
    limit: Optional[int] = None,
) -> dict[str, Any]:
    out: dict[str, Any] = {"type": "scopes", "scopes": list(scopes)}
    if authors is not None:
        out["authors"] = _normalize_authors(authors)
    if since is not None:
        out["since"] = int(since)
    resolved_before = _resolve_before(before=before, until=until)
    if resolved_before is not None:
        out["before"] = [resolved_before[0], resolved_before[1]]
    if limit is not None:
        out["limit"] = int(limit)
    return out


def filter_authors(
    authors: Union[BytesLike, Sequence[BytesLike]],
    *,
    since: Optional[int] = None,
    until: Optional[int] = None,
    before: Optional[tuple[int, BytesLike]] = None,
    limit: Optional[int] = None,
) -> dict[str, Any]:
    out: dict[str, Any] = {"type": "authors", "authors": _normalize_authors(authors)}
    if since is not None:
        out["since"] = int(since)
    resolved_before = _resolve_before(before=before, until=until)
    if resolved_before is not None:
        out["before"] = [resolved_before[0], resolved_before[1]]
    if limit is not None:
        out["limit"] = int(limit)
    return out


# --- Data types ---------------------------------------------------------------


@dataclass(frozen=True)
class SubmitResult:
    status: str
    reason: Optional[str] = None

    @property
    def ok(self) -> bool:
        return self.status in ("new", "known")

    @classmethod
    def from_rpc(cls, value: Any) -> SubmitResult:
        if isinstance(value, str):
            return cls(status=value, reason=None)
        if isinstance(value, dict):
            return cls(status=str(value.get("status", "")), reason=value.get("reason"))
        raise MessagingError(f"unexpected statement_submit response: {value!r}")


@dataclass(frozen=True)
class StatementPage:
    statements: list[str]
    next_cursor: Optional[tuple[int, str]]
    truncated: bool

    @classmethod
    def from_rpc(cls, value: dict[str, Any]) -> StatementPage:
        nc = value.get("nextCursor")
        cursor = (int(nc[0]), str(nc[1])) if nc is not None else None
        return cls(
            statements=[str(s) for s in value.get("statements") or []],
            next_cursor=cursor,
            truncated=bool(value.get("truncated", False)),
        )


@dataclass(frozen=True)
class StatementEvent:
    kind: str  # "page" | "caughtUp" | "statement"
    page: Optional[StatementPage] = None
    caught_up: Optional[bool] = None
    statement: Optional[str] = None

    @classmethod
    def from_rpc(cls, value: dict[str, Any]) -> StatementEvent:
        if "page" in value:
            return cls(kind="page", page=StatementPage.from_rpc(value["page"]))
        if "caughtUp" in value:
            return cls(kind="caughtUp", caught_up=bool(value["caughtUp"]))
        if "statement" in value:
            return cls(kind="statement", statement=str(value["statement"]))
        raise MessagingError(f"unexpected statement_event payload: {value!r}")


@dataclass(frozen=True)
class AccountStatus:
    used_bytes: int
    budget_bytes: int
    remaining_bytes: int
    token_bucket_bytes: int

    @classmethod
    def from_rpc(cls, value: dict[str, Any]) -> AccountStatus:
        return cls(
            used_bytes=int(value["usedBytes"]),
            budget_bytes=int(value["budgetBytes"]),
            remaining_bytes=int(value["remainingBytes"]),
            token_bucket_bytes=int(value["tokenBucketBytes"]),
        )


@dataclass(frozen=True)
class StatementStatus:
    archive: bool
    retention_ms: int
    max_store_bytes: int
    global_bytes: int
    disk_horizon_ms: int
    caught_up: bool
    account: Optional[AccountStatus] = None

    @classmethod
    def from_rpc(cls, value: dict[str, Any]) -> StatementStatus:
        acc = value.get("account")
        return cls(
            archive=bool(value.get("archive", False)),
            retention_ms=int(value["retentionMs"]),
            max_store_bytes=int(value["maxStoreBytes"]),
            global_bytes=int(value["globalBytes"]),
            disk_horizon_ms=int(value["diskHorizonMs"]),
            caught_up=bool(value.get("caughtUp", False)),
            account=AccountStatus.from_rpc(acc) if isinstance(acc, dict) else None,
        )


@dataclass(frozen=True)
class SentStatement:
    id: str
    raw: str
    result: SubmitResult


@dataclass(frozen=True)
class VerifiedMessage:
    id: str
    author: str
    author_hex: str
    signer: str
    time_ms: int
    data: bytes
    space_id: Optional[str] = None
    channel_id: Optional[int] = None

    @property
    def text(self) -> Optional[str]:
        try:
            return self.data.decode("utf-8")
        except UnicodeDecodeError:
            return None


@dataclass(frozen=True)
class VerifiedModAction:
    id: str
    author: str
    author_hex: str
    signer: str
    time_ms: int
    action: dict[str, Any]


@dataclass(frozen=True)
class MessagePage:
    messages: list[VerifiedMessage]
    next_cursor: Optional[tuple[int, str]]
    truncated: bool


@dataclass(frozen=True)
class LiveMessageEvent:
    kind: str  # "page" | "caughtUp" | "message"
    page: Optional[MessagePage] = None
    caught_up: Optional[bool] = None
    message: Optional[VerifiedMessage] = None


def _fold_active_bans(actions: Sequence[VerifiedModAction]) -> list[str]:
    latest: dict[str, tuple[tuple[int, str], bool]] = {}
    for item in actions:
        if item.action.get("kind") != "ban":
            continue
        account = str(item.action["account"])
        order = (item.time_ms, item.id)
        prev = latest.get(account)
        if prev is None or order > prev[0]:
            latest[account] = (order, bool(item.action["active"]))
    return [
        account
        for account, (_ord, active) in sorted(latest.items(), key=lambda kv: kv[1][0], reverse=True)
        if active
    ]


# --- Messaging client ---------------------------------------------------------


class Messaging:
    """Account messaging namespace on :class:`Client` (``client.messaging``)."""

    def __init__(self, client: Any):
        self._client = client
        self._genesis_cache: Optional[str] = None
        self._slot_clock: dict[str, int] = {}

    def _next_time_ms(self, slot_key: Optional[str], time_ms: Optional[int]) -> int:
        if time_ms is not None:
            return int(time_ms)
        now = _now_ms()
        if slot_key is None:
            return now
        prev = self._slot_clock.get(slot_key, 0)
        ts = now if now > prev else prev + 1
        self._slot_clock[slot_key] = ts
        return ts

    async def genesis_hash(self) -> str:
        if self._genesis_cache is None:
            gh = await self._client._substrate.block_hash(0)
            self._genesis_cache = _to_hex(gh, expected_len=32, label="genesis_hash")
        return self._genesis_cache

    async def _resolve_space_id(self, space: SpaceRef) -> str:
        if space is None or isinstance(space, int):
            for info in await self.spaces():
                if info.netuid == space:
                    return info.id
            raise MessagingError(f"no live messaging space for netuid={space!r}", kind="not_found")
        return _to_hex(space, expected_len=32, label="space_id")

    # --- On-chain authority ---------------------------------------------------

    async def add_proxy(
        self,
        wallet: Any,
        delegate: BytesLike,
        *,
        delay: int = 0,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Authorize ``delegate`` as a ``ProxyType::Messaging`` signer for ``wallet``."""
        intent = AddProxy(
            delegate_ss58=_account_ss58(delegate),
            proxy_type="Messaging",
            delay=int(delay),
        )
        return await self._client.execute(
            intent, wallet, wait_for_finalization=wait_for_finalization
        )

    async def remove_proxy(
        self,
        wallet: Any,
        delegate: BytesLike,
        *,
        delay: int = 0,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Revoke ``delegate``'s ``ProxyType::Messaging`` proxy from ``wallet``."""
        intent = RemoveProxy(
            delegate_ss58=_account_ss58(delegate),
            proxy_type="Messaging",
            delay=int(delay),
        )
        return await self._client.execute(
            intent, wallet, wait_for_finalization=wait_for_finalization
        )

    async def configure_space(
        self,
        wallet: Any,
        netuid: Optional[int],
        channels: Sequence[dict[str, Any]],
        moderators: Sequence[str] = (),
        *,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Configure channels and extra moderators for a public space on chain."""
        intent = SetMessagingSpace(
            netuid=netuid,
            channels=list(channels),
            moderators=list(moderators),
        )
        return await self._client.execute(
            intent, wallet, wait_for_finalization=wait_for_finalization
        )

    async def spaces(self) -> list[MessagingSpaceInfo]:
        return await _read_spaces(self._client)

    async def can_sign(self, author: BytesLike, signer: BytesLike) -> bool:
        author_hex = _account_hex(author)
        signer_hex = _account_hex(signer)
        if author_hex == signer_hex:
            return True
        return await _read_can_sign(
            self._client, _account_ss58(author_hex), _account_ss58(signer_hex)
        )

    async def budget(self, account: BytesLike) -> int:
        return await _read_budget(self._client, _account_ss58(account))

    async def can_post(
        self, account: BytesLike, netuid: Optional[int] = None, channel_id: int = 0
    ) -> bool:
        return await _read_can_post(self._client, _account_ss58(account), netuid, channel_id)

    async def resolve_encryption_key(self, account: BytesLike) -> str:
        """Resolve an account's canonical encryption key (0x-hex): first zero-delay
        ``ProxyType::Messaging`` delegate in ``Proxy::Proxies``, else ``account`` itself."""
        acc_hex = _account_hex(account)
        acc_ss58 = _account_ss58(acc_hex)
        raw = await self._client._substrate.query("Proxy", "Proxies", [acc_ss58])
        if raw:
            delegations = raw[0] if isinstance(raw, (list, tuple)) else []
            for entry in delegations or ():
                if not isinstance(entry, dict):
                    continue
                ptype = entry.get("proxy_type")
                if isinstance(ptype, dict):
                    ptype = next(iter(ptype.keys()), None)
                if str(ptype) == "Messaging" and int(entry.get("delay", 0)) == 0:
                    delegate = entry.get("delegate")
                    if delegate is not None:
                        return _account_hex(delegate)
        return acc_hex

    # --- Raw statement store RPC & helpers ------------------------------------

    async def submit_statement(self, raw: BytesLike) -> SubmitResult:
        res = await self._client._substrate.rpc_request("statement_submit", [_to_hex(raw)])
        return SubmitResult.from_rpc(res)

    async def read_statements(self, flt: dict[str, Any]) -> StatementPage:
        res = await self._client._substrate.rpc_request("statement_read", [flt])
        return StatementPage.from_rpc(res)

    async def status(self, account: Optional[BytesLike] = None) -> StatementStatus:
        params: list[Any] = [_account_hex(account) if account is not None else None]
        res = await self._client._substrate.rpc_request("statement_status", params)
        return StatementStatus.from_rpc(res)

    async def subscribe_statements(self, flt: dict[str, Any]) -> AsyncIterator[StatementEvent]:
        async for raw_evt in self._client._substrate.rpc_subscribe(
            "statement_subscribe", [flt], "statement_unsubscribe"
        ):
            if isinstance(raw_evt, dict):
                yield StatementEvent.from_rpc(raw_evt)

    def decode_statement_header(self, raw: BytesLike) -> dict[str, Any]:
        return _call_core("statement.decode_header", {"raw": _to_hex(raw)})

    async def verify_statement(self, raw: BytesLike) -> dict[str, Any]:
        verified = _call_core(
            "statement.verify",
            {"genesis": await self.genesis_hash(), "raw": _to_hex(raw)},
        )
        if not await self.can_sign(verified["author"], verified["signer"]):
            raise MessagingError(
                "signer is not authorized for statement author", kind="invalid_signature"
            )
        return verified

    async def sign_raw_statement(
        self,
        signer: Any,
        scope: dict[str, Any],
        data: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        channel: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
    ) -> tuple[str, str]:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "scope": scope,
            "channel": (
                _to_hex(channel, expected_len=32, label="channel") if channel is not None else None
            ),
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
            "data": _to_hex(data),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        res = _call_core("statement.sign_raw", payload, kp)
        return (res["hash"], res["raw"])

    # --- Internal helpers -----------------------------------------------------

    async def _check_signer(
        self, author_hex: str, signer_hex: str, cache: dict[tuple[str, str], bool]
    ) -> bool:
        if author_hex == signer_hex:
            return True
        pair = (author_hex, signer_hex)
        if pair in cache:
            return cache[pair]
        ok = await self.can_sign(author_hex, signer_hex)
        cache[pair] = ok
        return ok

    def _to_verified_message(
        self,
        opened: dict[str, Any],
        *,
        space_id: Optional[str] = None,
        channel_id: Optional[int] = None,
    ) -> VerifiedMessage:
        author_hex = opened["author"]
        return VerifiedMessage(
            id=opened["hash"],
            author=_account_ss58(author_hex),
            author_hex=author_hex,
            signer=opened["signer"],
            time_ms=int(opened["time"]),
            data=_from_hex(opened["data"]),
            space_id=space_id,
            channel_id=channel_id,
        )

    async def _iter_messages(
        self,
        build_filter: Callable[[Optional[tuple[int, str]]], dict[str, Any]],
        decode_batch: Callable[[Sequence[str]], Awaitable[list[VerifiedMessage]]],
        *,
        max_items: Optional[int] = None,
    ) -> AsyncIterator[VerifiedMessage]:
        cursor: Optional[tuple[int, str]] = None
        yielded = 0
        while True:
            page = await self.read_statements(build_filter(cursor))
            for item in await decode_batch(page.statements):
                yield item
                yielded += 1
                if max_items is not None and yielded >= max_items:
                    return
            if not page.truncated or page.next_cursor is None or page.next_cursor == cursor:
                return
            cursor = page.next_cursor

    async def _subscribe_messages(
        self,
        flt: dict[str, Any],
        decode_batch: Callable[[Sequence[str]], Awaitable[list[VerifiedMessage]]],
    ) -> AsyncIterator[LiveMessageEvent]:
        async for evt in self.subscribe_statements(flt):
            if evt.kind == "page" and evt.page is not None:
                msgs = await decode_batch(evt.page.statements)
                yield LiveMessageEvent(
                    kind="page",
                    page=MessagePage(
                        messages=msgs,
                        next_cursor=evt.page.next_cursor,
                        truncated=evt.page.truncated,
                    ),
                )
            elif evt.kind == "caughtUp":
                yield LiveMessageEvent(kind="caughtUp", caught_up=evt.caught_up)
            elif evt.kind == "statement" and evt.statement is not None:
                for m in await decode_batch([evt.statement]):
                    yield LiveMessageEvent(kind="message", message=m)

    # --- Public channels & moderation -----------------------------------------

    async def send_public(
        self,
        signer: Any,
        space: SpaceRef,
        data: Union[str, bytes, bytearray],
        *,
        channel_id: int = 0,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Build, sign, and submit a public channel message."""
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        space_hex = await self._resolve_space_id(space)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "space": space_hex,
            "channelId": int(channel_id),
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
            "data": _payload_hex(data),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        built = _call_core("public.build_message", payload, kp)
        result = await self.submit_statement(built["raw"])
        _check_submit(result, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=result)

    async def _open_public_batch(
        self,
        raws: Sequence[str],
        genesis: str,
        signer_cache: dict[tuple[str, str], bool],
        *,
        expected_space: Optional[str] = None,
        expected_channels: Optional[set[int]] = None,
    ) -> list[VerifiedMessage]:
        out: list[VerifiedMessage] = []
        for raw in raws:
            try:
                hdr = self.decode_statement_header(raw)
                scope = hdr.get("scope") or {}
                if scope.get("kind") != "public":
                    continue
                sp = str(scope["space"])
                ch = int(scope["channelId"])
                if expected_space is not None and sp != expected_space:
                    continue
                if expected_channels is not None and ch not in expected_channels:
                    continue
                if not await self._check_signer(hdr["author"], hdr["signer"], signer_cache):
                    continue
                opened = _call_core(
                    "public.open_message",
                    {"genesis": genesis, "raw": raw, "space": sp, "channelId": ch},
                )
                out.append(self._to_verified_message(opened, space_id=sp, channel_id=ch))
            except MessagingError:
                continue
        return out

    async def _resolve_public_channels(
        self,
        space_hex: str,
        channel_id: Optional[int],
        channels: Optional[Sequence[int]],
    ) -> list[int]:
        if channels is not None:
            return list(dict.fromkeys(int(c) for c in channels))
        if channel_id is not None:
            return [int(channel_id)]
        for info in await self.spaces():
            if info.id == space_hex:
                return [ch.id for ch in info.channels]
        return []

    async def get_public_messages(self, ids: Sequence[BytesLike]) -> list[VerifiedMessage]:
        unique_ids = list(dict.fromkeys(_to_hex(h, expected_len=32, label="id") for h in ids))
        if not unique_ids:
            return []
        genesis = await self.genesis_hash()
        signer_cache: dict[tuple[str, str], bool] = {}
        out: list[VerifiedMessage] = []
        for start in range(0, len(unique_ids), 128):
            page = await self.read_statements(filter_ids(unique_ids[start : start + 128]))
            out.extend(await self._open_public_batch(page.statements, genesis, signer_cache))
        return out

    async def read_public(
        self,
        space: SpaceRef = None,
        *,
        channel_id: Optional[int] = 0,
        channels: Optional[Sequence[int]] = None,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        before: Optional[tuple[int, BytesLike]] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> MessagePage:
        space_hex = await self._resolve_space_id(space)
        channel_ids = await self._resolve_public_channels(space_hex, channel_id, channels)
        if not channel_ids:
            return MessagePage(messages=[], next_cursor=None, truncated=False)
        genesis = await self.genesis_hash()
        page = await self.read_statements(
            filter_scopes(
                [scope_public(space_hex, ch) for ch in channel_ids],
                authors=authors,
                since=since,
                before=_resolve_before(before=before, cursor=cursor, until=until),
                limit=limit,
            )
        )
        msgs = await self._open_public_batch(
            page.statements,
            genesis,
            {},
            expected_space=space_hex,
            expected_channels=set(channel_ids),
        )
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def iter_public(
        self,
        space: SpaceRef = None,
        *,
        channel_id: Optional[int] = 0,
        channels: Optional[Sequence[int]] = None,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        page_size: int = 100,
        max_items: Optional[int] = None,
    ) -> AsyncIterator[VerifiedMessage]:
        space_hex = await self._resolve_space_id(space)
        channel_ids = await self._resolve_public_channels(space_hex, channel_id, channels)
        if not channel_ids:
            return
        genesis = await self.genesis_hash()
        scopes = [scope_public(space_hex, ch) for ch in channel_ids]
        expected_channels = set(channel_ids)
        signer_cache: dict[tuple[str, str], bool] = {}
        async for msg in self._iter_messages(
            lambda cur: filter_scopes(
                scopes,
                authors=authors,
                since=since,
                before=_resolve_before(cursor=cur, until=until),
                limit=page_size,
            ),
            lambda raws: self._open_public_batch(
                raws,
                genesis,
                signer_cache,
                expected_space=space_hex,
                expected_channels=expected_channels,
            ),
            max_items=max_items,
        ):
            yield msg

    async def subscribe_public(
        self,
        space: SpaceRef = None,
        *,
        channel_id: Optional[int] = 0,
        channels: Optional[Sequence[int]] = None,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        limit: int = 100,
    ) -> AsyncIterator[LiveMessageEvent]:
        space_hex = await self._resolve_space_id(space)
        channel_ids = await self._resolve_public_channels(space_hex, channel_id, channels)
        if not channel_ids:
            return
        genesis = await self.genesis_hash()
        expected_channels = set(channel_ids)
        signer_cache: dict[tuple[str, str], bool] = {}
        flt = filter_scopes(
            [scope_public(space_hex, ch) for ch in channel_ids],
            authors=authors,
            since=since,
            limit=limit,
        )
        async for evt in self._subscribe_messages(
            flt,
            lambda raws: self._open_public_batch(
                raws,
                genesis,
                signer_cache,
                expected_space=space_hex,
                expected_channels=expected_channels,
            ),
        ):
            yield evt

    async def read_by_author(
        self,
        authors: Union[BytesLike, Sequence[BytesLike]],
        *,
        since: Optional[int] = None,
        until: Optional[int] = None,
        before: Optional[tuple[int, BytesLike]] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> MessagePage:
        genesis = await self.genesis_hash()
        page = await self.read_statements(
            filter_authors(
                authors,
                since=since,
                before=_resolve_before(before=before, cursor=cursor, until=until),
                limit=limit,
            )
        )
        msgs = await self._open_public_batch(page.statements, genesis, {})
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def iter_by_author(
        self,
        authors: Union[BytesLike, Sequence[BytesLike]],
        *,
        since: Optional[int] = None,
        until: Optional[int] = None,
        page_size: int = 100,
        max_items: Optional[int] = None,
    ) -> AsyncIterator[VerifiedMessage]:
        genesis = await self.genesis_hash()
        signer_cache: dict[tuple[str, str], bool] = {}
        async for msg in self._iter_messages(
            lambda cur: filter_authors(
                authors,
                since=since,
                before=_resolve_before(cursor=cur, until=until),
                limit=page_size,
            ),
            lambda raws: self._open_public_batch(raws, genesis, signer_cache),
            max_items=max_items,
        ):
            yield msg

    async def subscribe_by_author(
        self,
        authors: Union[BytesLike, Sequence[BytesLike]],
        *,
        since: Optional[int] = None,
        limit: int = 100,
    ) -> AsyncIterator[LiveMessageEvent]:
        genesis = await self.genesis_hash()
        signer_cache: dict[tuple[str, str], bool] = {}
        async for evt in self._subscribe_messages(
            filter_authors(authors, since=since, limit=limit),
            lambda raws: self._open_public_batch(raws, genesis, signer_cache),
        ):
            yield evt

    async def _send_mod(
        self,
        signer: Any,
        space: SpaceRef,
        action: dict[str, Any],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        mod_hex = _account_hex(author) if author is not None else _account_hex(kp.ss58_address)
        space_hex = await self._resolve_space_id(space)
        target_key = action.get("target") or action.get("account") or ""
        slot_key = f"pubmod:{mod_hex}:{space_hex}:{action['kind']}:{target_key}"
        built = _call_core(
            "public.build_mod_action",
            {
                "genesis": await self.genesis_hash(),
                "moderator": mod_hex,
                "space": space_hex,
                "timeMs": self._next_time_ms(slot_key, time_ms),
                "action": action,
            },
            kp,
        )
        result = await self.submit_statement(built["raw"])
        _check_submit(result, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=result)

    async def remove_message(
        self,
        signer: Any,
        space: SpaceRef,
        target_id: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        return await self._send_mod(
            signer,
            space,
            {"kind": "remove", "target": _to_hex(target_id, expected_len=32, label="target_id")},
            author=author,
            time_ms=time_ms,
            use_hotkey=use_hotkey,
            check=check,
        )

    async def ban(
        self,
        signer: Any,
        space: SpaceRef,
        account: BytesLike,
        *,
        active: bool = True,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        return await self._send_mod(
            signer,
            space,
            {"kind": "ban", "account": _account_hex(account), "active": bool(active)},
            author=author,
            time_ms=time_ms,
            use_hotkey=use_hotkey,
            check=check,
        )

    async def read_moderation(
        self,
        space: SpaceRef = None,
        *,
        since: Optional[int] = None,
        until: Optional[int] = None,
        before: Optional[tuple[int, BytesLike]] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> list[VerifiedModAction]:
        space_hex = await self._resolve_space_id(space)
        genesis = await self.genesis_hash()
        page = await self.read_statements(
            filter_scopes(
                [scope_moderation(space_hex)],
                since=since,
                before=_resolve_before(before=before, cursor=cursor, until=until),
                limit=limit,
            )
        )
        signer_cache: dict[tuple[str, str], bool] = {}
        out: list[VerifiedModAction] = []
        for raw in page.statements:
            try:
                hdr = self.decode_statement_header(raw)
                if not await self._check_signer(hdr["author"], hdr["signer"], signer_cache):
                    continue
                opened = _call_core(
                    "public.open_mod_action",
                    {"genesis": genesis, "raw": raw, "space": space_hex},
                )
                out.append(
                    VerifiedModAction(
                        id=opened["hash"],
                        author=_account_ss58(opened["author"]),
                        author_hex=opened["author"],
                        signer=opened["signer"],
                        time_ms=int(opened["time"]),
                        action=_format_mod_action_out(opened["action"]),
                    )
                )
            except MessagingError:
                continue
        return out

    async def active_bans(self, space: SpaceRef = None, *, limit: int = 500) -> list[str]:
        space_hex = await self._resolve_space_id(space)
        actions: list[VerifiedModAction] = []
        cursor: Optional[tuple[int, str]] = None
        while len(actions) < limit:
            page = await self.read_statements(
                filter_scopes(
                    [scope_moderation(space_hex)],
                    before=cursor,
                    limit=min(limit - len(actions), 500),
                )
            )
            genesis = await self.genesis_hash()
            signer_cache: dict[tuple[str, str], bool] = {}
            for raw in page.statements:
                try:
                    hdr = self.decode_statement_header(raw)
                    if not await self._check_signer(hdr["author"], hdr["signer"], signer_cache):
                        continue
                    opened = _call_core(
                        "public.open_mod_action",
                        {"genesis": genesis, "raw": raw, "space": space_hex},
                    )
                    actions.append(
                        VerifiedModAction(
                            id=opened["hash"],
                            author=_account_ss58(opened["author"]),
                            author_hex=opened["author"],
                            signer=opened["signer"],
                            time_ms=int(opened["time"]),
                            action=_format_mod_action_out(opened["action"]),
                        )
                    )
                except MessagingError:
                    continue
            if not page.truncated or page.next_cursor is None or page.next_cursor == cursor:
                break
            cursor = page.next_cursor
        return _fold_active_bans(actions)

    # --- Universal zero-setup direct messages ---------------------------------

    async def send_dm(
        self,
        signer: Any,
        recipient: BytesLike,
        data: Union[str, bytes, bytearray],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Encrypt and submit a zero-setup DM to ``recipient`` (or its active Messaging proxy)."""
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        target_key = await self.resolve_encryption_key(recipient)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "recipient": target_key,
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
            "data": _payload_hex(data),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        built = _call_core("dm.build_message", payload, kp)
        result = await self.submit_statement(built["raw"])
        _check_submit(result, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=result)

    async def _open_dm_batch(
        self,
        raws: Sequence[str],
        genesis: str,
        kp: Any,
        signer_cache: dict[tuple[str, str], bool],
        *,
        outgoing_recipients: Sequence[str] = (),
    ) -> list[VerifiedMessage]:
        me_pub_hex = _account_hex(kp.ss58_address)
        out: list[VerifiedMessage] = []
        for raw in raws:
            try:
                hdr = self.decode_statement_header(raw)
                if not await self._check_signer(hdr["author"], hdr["signer"], signer_cache):
                    continue
                if hdr["signer"] == me_pub_hex and outgoing_recipients:
                    opened = None
                    for recip in outgoing_recipients:
                        try:
                            opened = _call_core(
                                "dm.open_message",
                                {"genesis": genesis, "raw": raw, "recipient": recip},
                                kp,
                            )
                            break
                        except MessagingError:
                            continue
                    if opened is not None:
                        out.append(self._to_verified_message(opened))
                else:
                    opened = _call_core("dm.open_message", {"genesis": genesis, "raw": raw}, kp)
                    out.append(self._to_verified_message(opened))
            except MessagingError:
                continue
        return out

    async def read_inbox(
        self,
        signer: Any,
        *,
        since: Optional[int] = None,
        until: Optional[int] = None,
        before: Optional[tuple[int, BytesLike]] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
        use_hotkey: bool = False,
    ) -> MessagePage:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis = await self.genesis_hash()
        topic = _call_core(
            "derive.dm_topic",
            {"genesis": genesis, "recipient": _account_hex(kp.ss58_address)},
        )["topic"]
        page = await self.read_statements(
            filter_scopes(
                [scope_private(topic)],
                since=since,
                before=_resolve_before(before=before, cursor=cursor, until=until),
                limit=limit,
            )
        )
        msgs = await self._open_dm_batch(page.statements, genesis, kp, {})
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def subscribe_inbox(
        self,
        signer: Any,
        *,
        since: Optional[int] = None,
        limit: int = 100,
        use_hotkey: bool = False,
    ) -> AsyncIterator[LiveMessageEvent]:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis = await self.genesis_hash()
        topic = _call_core(
            "derive.dm_topic",
            {"genesis": genesis, "recipient": _account_hex(kp.ss58_address)},
        )["topic"]
        signer_cache: dict[tuple[str, str], bool] = {}
        async for evt in self._subscribe_messages(
            filter_scopes([scope_private(topic)], since=since, limit=limit),
            lambda raws: self._open_dm_batch(raws, genesis, kp, signer_cache),
        ):
            yield evt

    async def _dm_conversation(
        self, genesis: str, me_pub_hex: str, peer_hex: str
    ) -> tuple[list[dict[str, Any]], list[str]]:
        peer_target = await self.resolve_encryption_key(peer_hex)
        outgoing_targets = list(dict.fromkeys([peer_target, peer_hex]))
        topics = [
            _call_core("derive.dm_topic", {"genesis": genesis, "recipient": target})["topic"]
            for target in dict.fromkeys([me_pub_hex, *outgoing_targets])
        ]
        return ([scope_private(t) for t in dict.fromkeys(topics)], outgoing_targets)

    async def read_dm(
        self,
        signer: Any,
        peer: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        before: Optional[tuple[int, BytesLike]] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
        use_hotkey: bool = False,
    ) -> MessagePage:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis = await self.genesis_hash()
        me_pub_hex = _account_hex(kp.ss58_address)
        me_author_hex = _account_hex(author) if author is not None else me_pub_hex
        peer_hex = _account_hex(peer)
        scopes, outgoing_targets = await self._dm_conversation(genesis, me_pub_hex, peer_hex)
        authors = list(dict.fromkeys([me_author_hex, peer_hex]))
        page = await self.read_statements(
            filter_scopes(
                scopes,
                authors=authors,
                since=since,
                before=_resolve_before(before=before, cursor=cursor, until=until),
                limit=limit,
            )
        )
        msgs = await self._open_dm_batch(
            page.statements, genesis, kp, {}, outgoing_recipients=outgoing_targets
        )
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def iter_dm(
        self,
        signer: Any,
        peer: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        page_size: int = 100,
        max_items: Optional[int] = None,
        use_hotkey: bool = False,
    ) -> AsyncIterator[VerifiedMessage]:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis = await self.genesis_hash()
        me_pub_hex = _account_hex(kp.ss58_address)
        me_author_hex = _account_hex(author) if author is not None else me_pub_hex
        peer_hex = _account_hex(peer)
        scopes, outgoing_targets = await self._dm_conversation(genesis, me_pub_hex, peer_hex)
        authors = list(dict.fromkeys([me_author_hex, peer_hex]))
        signer_cache: dict[tuple[str, str], bool] = {}
        async for msg in self._iter_messages(
            lambda cur: filter_scopes(
                scopes,
                authors=authors,
                since=since,
                before=_resolve_before(cursor=cur, until=until),
                limit=page_size,
            ),
            lambda raws: self._open_dm_batch(
                raws, genesis, kp, signer_cache, outgoing_recipients=outgoing_targets
            ),
            max_items=max_items,
        ):
            yield msg

    async def subscribe_dm(
        self,
        signer: Any,
        peer: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        since: Optional[int] = None,
        limit: int = 100,
        use_hotkey: bool = False,
    ) -> AsyncIterator[LiveMessageEvent]:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis = await self.genesis_hash()
        me_pub_hex = _account_hex(kp.ss58_address)
        me_author_hex = _account_hex(author) if author is not None else me_pub_hex
        peer_hex = _account_hex(peer)
        scopes, outgoing_targets = await self._dm_conversation(genesis, me_pub_hex, peer_hex)
        authors = list(dict.fromkeys([me_author_hex, peer_hex]))
        signer_cache: dict[tuple[str, str], bool] = {}
        async for evt in self._subscribe_messages(
            filter_scopes(scopes, authors=authors, since=since, limit=limit),
            lambda raws: self._open_dm_batch(
                raws, genesis, kp, signer_cache, outgoing_recipients=outgoing_targets
            ),
        ):
            yield evt


__all__ = [
    "AccountStatus",
    "LiveMessageEvent",
    "MessagePage",
    "Messaging",
    "MessagingChannelInfo",
    "MessagingError",
    "MessagingSpaceInfo",
    "SentStatement",
    "StatementEvent",
    "StatementPage",
    "StatementStatus",
    "SubmitResult",
    "VerifiedMessage",
    "VerifiedModAction",
    "filter_authors",
    "filter_ids",
    "filter_scopes",
    "scope_moderation",
    "scope_private",
    "scope_public",
]
