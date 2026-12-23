"""Off-chain account messaging over Subtensor's chain-gated statement store."""

from __future__ import annotations

import asyncio
import json
import time
from collections import deque
from dataclasses import dataclass
from typing import Any, AsyncIterator, Callable, Optional, Sequence, Union

import bittensor_core as _core

from ._transport.codec import ss58_decode, ss58_encode
from .reads.messaging import (
    MessagingSpaceInfo,
)
from .reads.messaging import (
    messaging_budget as _read_budget,
)
from .reads.messaging import (
    messaging_can_post as _read_can_post,
)
from .reads.messaging import (
    messaging_can_sign as _read_can_sign,
)
from .reads.messaging import (
    messaging_spaces as _read_spaces,
)
from .result import BittensorError

BytesLike = Union[str, bytes, bytearray]
SpaceRef = Union[BytesLike, int, MessagingSpaceInfo, None]

_REFUSAL_HINTS: dict[str, str] = {
    "outOfWindow": "timestamp outside node clock skew (60s) or 30-day retention window",
    "unauthorized": (
        "signer not authorized, account below 0.1 TAO / neuron floor, or PostRule failed"
    ),
    "removed": "message was removed by a space moderator",
    "banned": "author is banned in this space",
    "superseded": "a newer statement already occupies this replacement slot",
    "budgetExceeded": "account byte quota exceeded; stake more TAO or let older messages age out",
    "rateLimited": "local ingress rate limit reached; retry shortly",
    "malformed": "invalid statement encoding, size limit exceeded, or bad signature",
    "internalError": "node statement store reported an internal error",
}


class MessagingError(BittensorError):
    """Error raised by client-side messaging crypto or node refusal."""

    def __init__(
        self,
        message: str,
        *,
        kind: str = "messaging_error",
        statement_id: Optional[str] = None,
        reason: Optional[str] = None,
    ):
        super().__init__(message)
        self.kind = kind
        self.statement_id = statement_id
        self.reason = reason


def _check_submit(result: SubmitResult, statement_id: str, check: bool) -> None:
    if not check or result.ok:
        return
    reason = result.reason or result.status
    hint = _REFUSAL_HINTS.get(reason)
    detail = f" ({hint})" if hint else ""
    raise MessagingError(
        f"statement {statement_id} rejected: {reason}{detail}",
        kind=result.status,
        statement_id=statement_id,
        reason=result.reason,
    )


def _resolve_keypair(signer: Any, *, use_hotkey: bool = False) -> Any:
    if isinstance(signer, _core.Keypair):
        return signer
    for attr in ("hotkey", "keypair") if use_hotkey else ("coldkey", "keypair", "hotkey"):
        candidate = getattr(signer, attr, None)
        if candidate is None:
            continue
        if isinstance(candidate, _core.Keypair):
            return candidate
        inner = getattr(candidate, "_kp", None) or getattr(candidate, "keypair", None)
        if isinstance(inner, _core.Keypair):
            return inner
    raise MessagingError("expected a Wallet or bittensor_core.Keypair signer", kind="invalid_key")


def _call_core(operation: str, payload: dict[str, Any], signer: Any = None) -> dict[str, Any]:
    raw_resp = _core.messaging_call(operation, json.dumps(payload), signer)
    resp = json.loads(raw_resp)
    if "error" in resp:
        err = resp["error"]
        raise MessagingError(
            err.get("message", "messaging core error"), kind=err.get("kind", "error")
        )
    return resp["value"]


def _now_ms() -> int:
    return int(time.time() * 1000)


def _to_hex(value: BytesLike, *, expected_len: Optional[int] = None, label: str = "bytes") -> str:
    if isinstance(value, (bytes, bytearray)):
        raw = bytes(value)
    else:
        s = value.strip()
        s = s[2:] if s.startswith(("0x", "0X")) else s
        raw = bytes.fromhex(s)
    if expected_len is not None and len(raw) != expected_len:
        raise ValueError(f"{label} must be {expected_len} bytes, got {len(raw)}")
    return "0x" + raw.hex()


def _group_key_hex(value: Union[BytesLike, "GroupInfo"]) -> str:
    raw = value.group_key if isinstance(value, GroupInfo) else value
    return _to_hex(raw, expected_len=32, label="group_key")


def _payload_hex(
    data: Union[str, bytes, bytearray],
    *,
    reply_to: Optional[BytesLike] = None,
    kind: Optional[str] = None,
    meta: Optional[dict[str, Any]] = None,
) -> str:
    if not isinstance(data, (str, bytes, bytearray)):
        raise MessagingError("message payload must be str or bytes", kind="type")
    if meta is not None and not isinstance(meta, dict):
        raise MessagingError("meta must be a JSON object (dict)", kind="type")
    if reply_to is None and kind is None and meta is None:
        raw = data.encode("utf-8") if isinstance(data, str) else bytes(data)
        return "0x" + raw.hex()
    env: dict[str, Any] = {"_samp": 1}
    if isinstance(data, str):
        env["text"] = data
    else:
        env["dataHex"] = "0x" + bytes(data).hex()
    if reply_to is not None:
        env["replyTo"] = _to_hex(reply_to, expected_len=32, label="reply_to")
    if kind is not None:
        env["kind"] = str(kind)
    if meta is not None:
        env["meta"] = meta
    return "0x" + json.dumps(env, separators=(",", ":")).encode("utf-8").hex()


def _parse_envelope(
    data: bytes,
) -> tuple[bytes, Optional[str], Optional[str], Optional[str], Optional[dict[str, Any]]]:
    try:
        decoded = data.decode("utf-8")
    except UnicodeDecodeError:
        return data, None, None, None, None
    if decoded.startswith("{"):
        try:
            obj = json.loads(decoded)
        except ValueError:
            obj = None
        if isinstance(obj, dict) and type(obj.get("_samp")) is int and obj.get("_samp") == 1:
            reply_to = obj.get("replyTo")
            kind = obj.get("kind")
            meta = obj.get("meta")
            raw_text = obj.get("text")
            raw_hex = obj.get("dataHex")
            if isinstance(raw_text, str):
                try:
                    payload = raw_text.encode("utf-8")
                    text: Optional[str] = raw_text
                except ValueError:
                    return data, decoded, None, None, None
            elif isinstance(raw_hex, str):
                try:
                    payload = _from_hex(raw_hex)
                except ValueError:
                    return data, decoded, None, None, None
                try:
                    text = payload.decode("utf-8")
                except UnicodeDecodeError:
                    text = None
            else:
                payload = b""
                text = None
            return (
                payload,
                text,
                reply_to if isinstance(reply_to, str) else None,
                kind if isinstance(kind, str) else None,
                meta if isinstance(meta, dict) else None,
            )
    return data, decoded, None, None, None


def _eff_cursor(
    cursor: Optional[tuple[int, BytesLike]], until: Optional[int]
) -> Optional[tuple[int, BytesLike]]:
    if cursor is not None:
        return cursor
    return (int(until), "0x" + "ff" * 32) if until is not None else None


def _is_permanent_rpc_error(error: Exception) -> bool:
    code = getattr(error, "code", None)
    if isinstance(code, int) and code in (-32700, -32600, -32601, -32602, -32603):
        return True
    msg = str(error).lower()
    return any(
        needle in msg
        for needle in ("method not found", "invalid params", "invalid request", "not supported")
    )


def _from_hex(value: str) -> bytes:
    s = value[2:] if value.startswith(("0x", "0X")) else value
    return bytes.fromhex(s)


def _account_hex(account: BytesLike) -> str:
    if isinstance(account, (bytes, bytearray)):
        return _to_hex(account, expected_len=32, label="account")
    s = account.strip()
    if s.startswith(("0x", "0X")):
        return _to_hex(s, expected_len=32, label="account")
    if len(s) == 64:
        try:
            return _to_hex(s, expected_len=32, label="account")
        except ValueError:
            pass
    return _to_hex(ss58_decode(s), expected_len=32, label="account")


def _account_ss58(account: BytesLike, ss58_format: int = 42) -> str:
    return ss58_encode(_from_hex(_account_hex(account)), ss58_format)


def _normalize_authors(authors: Union[BytesLike, Sequence[BytesLike]]) -> list[str]:
    if isinstance(authors, (str, bytes, bytearray)):
        return [_account_hex(authors)]
    return [_account_hex(a) for a in authors]


def _page_filter(
    base: dict[str, Any],
    *,
    since: Optional[int] = None,
    cursor: Optional[tuple[int, BytesLike]] = None,
    limit: Optional[int] = None,
) -> dict[str, Any]:
    out = dict(base)
    if since is not None:
        out["since"] = int(since)
    if cursor is not None:
        out["before"] = [int(cursor[0]), _to_hex(cursor[1], expected_len=32, label="cursor hash")]
    if limit is not None:
        out["limit"] = int(limit)
    return out


# --- Scope & Filter builders --------------------------------------------------


def scope_public(space_id: BytesLike, channel_id: int = 0) -> dict[str, Any]:
    return {
        "kind": "public",
        "space": _to_hex(space_id, expected_len=32, label="space_id"),
        "channelId": int(channel_id),
    }


def scope_moderation(space_id: BytesLike) -> dict[str, Any]:
    return {"kind": "moderation", "space": _to_hex(space_id, expected_len=32, label="space_id")}


def scope_private(topic: BytesLike) -> dict[str, Any]:
    return {"kind": "private", "topic": _to_hex(topic, expected_len=32, label="topic")}


def filter_ids(ids: Sequence[BytesLike]) -> dict[str, Any]:
    return {"type": "ids", "ids": [_to_hex(h, expected_len=32, label="statement id") for h in ids]}


def filter_scopes(
    scopes: Sequence[dict[str, Any]],
    *,
    authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
    since: Optional[int] = None,
    cursor: Optional[tuple[int, BytesLike]] = None,
    limit: Optional[int] = None,
) -> dict[str, Any]:
    base: dict[str, Any] = {"type": "scopes", "scopes": list(scopes)}
    if authors is not None:
        base["authors"] = _normalize_authors(authors)
    return _page_filter(base, since=since, cursor=cursor, limit=limit)


def filter_authors(
    authors: Union[BytesLike, Sequence[BytesLike]],
    *,
    since: Optional[int] = None,
    cursor: Optional[tuple[int, BytesLike]] = None,
    limit: Optional[int] = None,
) -> dict[str, Any]:
    return _page_filter(
        {"type": "authors", "authors": _normalize_authors(authors)},
        since=since,
        cursor=cursor,
        limit=limit,
    )


# --- Typed RPC & verified models ----------------------------------------------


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
            return cls(status=value)
        if isinstance(value, dict):
            return cls(status=str(value.get("status", "unknown")), reason=value.get("reason"))
        raise MessagingError(f"unexpected statement_submit response: {value!r}")


@dataclass(frozen=True)
class StatementPage:
    statements: list[str]
    next_cursor: Optional[tuple[int, str]]
    truncated: bool

    @classmethod
    def from_rpc(cls, value: dict[str, Any]) -> StatementPage:
        nc = value.get("nextCursor")
        cursor = (
            (int(nc[0]), str(nc[1])) if isinstance(nc, (list, tuple)) and len(nc) == 2 else None
        )
        return cls(
            statements=[str(s) for s in value.get("statements", ())],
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
        raise MessagingError(f"unexpected statement_subscribe event: {value!r}")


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
            archive=bool(value["archive"]),
            retention_ms=int(value["retentionMs"]),
            max_store_bytes=int(value["maxStoreBytes"]),
            global_bytes=int(value["globalBytes"]),
            disk_horizon_ms=int(value["diskHorizonMs"]),
            caught_up=bool(value["caughtUp"]),
            account=AccountStatus.from_rpc(acc) if isinstance(acc, dict) else None,
        )


@dataclass(frozen=True)
class SentStatement:
    id: str
    raw: str
    result: SubmitResult


@dataclass(frozen=True)
class GroupInfo:
    group_key: str
    topic: str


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
    reply_to: Optional[str] = None
    kind: Optional[str] = None
    meta: Optional[dict[str, Any]] = None
    _has_text: bool = True

    @property
    def text(self) -> Optional[str]:
        if not self._has_text:
            return None
        try:
            return self.data.decode("utf-8")
        except UnicodeDecodeError:
            return None


@dataclass(frozen=True)
class VerifiedRecord:
    id: str
    author: str
    author_hex: str
    signer: str
    slot: str
    time_ms: int
    data: bytes

    @property
    def text(self) -> Optional[str]:
        try:
            return self.data.decode("utf-8")
        except UnicodeDecodeError:
            return None

    @property
    def json(self) -> Any:
        txt = self.text
        if txt is None:
            return None
        try:
            return json.loads(txt)
        except ValueError:
            return None


@dataclass(frozen=True)
class ConversationSummary:
    peer: str
    peer_hex: str
    last_message: VerifiedMessage
    message_count: int


@dataclass(frozen=True)
class AuthorProfile:
    account: str
    account_hex: str
    display_name: Optional[str]
    bio: Optional[str]
    owned_subnets: tuple[int, ...]
    moderated_subnets: tuple[Optional[int], ...]
    profile: Optional[dict[str, Any]] = None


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


def _format_mod_action(action: dict[str, Any]) -> dict[str, Any]:
    out = dict(action)
    if out.get("kind") == "ban" and "account" in out:
        out["account"] = _account_ss58(out["account"])
    return out


# --- High-level async client namespace (`client.messaging`) -------------------


class Messaging:
    """Async messaging namespace attached as ``client.messaging`` (and synced on ``Subtensor``)."""

    def __init__(self, client: Any):
        self._client = client
        self._genesis_hash: Optional[str] = None
        self._last_time_ms: int = 0

    def _next_time_ms(self, time_ms: Optional[int] = None) -> int:
        if time_ms is not None:
            return int(time_ms)
        t = max(_now_ms(), self._last_time_ms + 1)
        self._last_time_ms = t
        return t

    async def genesis_hash(self) -> str:
        if self._genesis_hash is None:
            self._genesis_hash = _to_hex(
                await self._client._substrate.block_hash(0), expected_len=32, label="genesis"
            )
        return self._genesis_hash

    async def _resolve_space_id(self, space: SpaceRef) -> str:
        if isinstance(space, MessagingSpaceInfo):
            return space.id
        if space is None or isinstance(space, int):
            for sp in await self.spaces():
                if sp.netuid == space:
                    return sp.id
            label = "general space" if space is None else f"subnet {space}"
            raise MessagingError(f"no live messaging space for {label}", kind="unknown_space")
        return _to_hex(space, expected_len=32, label="space_id")

    # --- On-chain reads & encryption key resolution ---------------------------

    async def spaces(self) -> list[MessagingSpaceInfo]:
        return await _read_spaces(self._client)

    async def can_sign(self, author: BytesLike, signer: BytesLike) -> bool:
        a, s = _account_hex(author), _account_hex(signer)
        return (
            True
            if a == s
            else await _read_can_sign(self._client, _account_ss58(a), _account_ss58(s))
        )

    async def budget(self, account: BytesLike) -> int:
        return await _read_budget(self._client, _account_ss58(account))

    async def can_post(
        self, account: BytesLike, space: SpaceRef = None, channel_id: int = 0
    ) -> bool:
        netuid: Optional[int]
        if isinstance(space, MessagingSpaceInfo):
            netuid = space.netuid
        elif space is None or isinstance(space, int):
            netuid = space
        else:
            space_hex = _to_hex(space, expected_len=32, label="space_id")
            match = next((sp for sp in await self.spaces() if sp.id == space_hex), None)
            if match is None:
                return False
            netuid = match.netuid
        return await _read_can_post(self._client, _account_ss58(account), netuid, channel_id)

    async def resolve_encryption_key(self, account: BytesLike) -> str:
        """First zero-delay ``Messaging`` delegate in ``Proxy::Proxies``, else ``account``."""
        acc_hex = _account_hex(account)
        raw = await self._client._substrate.query("Proxy", "Proxies", [_account_ss58(acc_hex)])
        delegations = raw[0] if isinstance(raw, (list, tuple)) and raw else []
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

    # --- Low-level statement store RPC ----------------------------------------

    async def submit_statement(self, raw: BytesLike) -> SubmitResult:
        res = await self._client._substrate.rpc_request("statement_submit", [_to_hex(raw)])
        return SubmitResult.from_rpc(res)

    async def read_statements(self, flt: dict[str, Any]) -> StatementPage:
        res = await self._client._substrate.rpc_request("statement_read", [flt])
        return StatementPage.from_rpc(res)

    async def status(self, account: Optional[BytesLike] = None) -> StatementStatus:
        param = _account_hex(account) if account is not None else None
        res = await self._client._substrate.rpc_request("statement_status", [param])
        return StatementStatus.from_rpc(res)

    async def subscribe_statements(self, flt: dict[str, Any]) -> AsyncIterator[StatementEvent]:
        async for ev in self._client._substrate.rpc_subscribe(
            "statement_subscribe", [flt], "statement_unsubscribe"
        ):
            yield StatementEvent.from_rpc(ev)

    async def verify_statement(self, raw: BytesLike) -> dict[str, Any]:
        return _call_core(
            "statement.verify", {"genesis": await self.genesis_hash(), "raw": _to_hex(raw)}
        )

    async def sign_raw_statement(
        self,
        signer: Any,
        scope: dict[str, Any],
        data: Union[str, bytes, bytearray],
        *,
        author: Optional[BytesLike] = None,
        channel: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
    ) -> dict[str, str]:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "scope": scope,
            "timeMs": self._next_time_ms(time_ms),
            "data": _payload_hex(data),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        if channel is not None:
            payload["channel"] = _to_hex(channel, expected_len=32, label="channel")
        return _call_core("statement.sign_raw", payload, kp)

    # --- Shared verification & streaming helpers ------------------------------

    async def _check_signer(
        self, author_hex: str, signer_hex: str, cache: dict[tuple[str, str], bool]
    ) -> bool:
        if author_hex == signer_hex:
            return True
        key = (author_hex, signer_hex)
        if key not in cache:
            cache[key] = await self.can_sign(author_hex, signer_hex)
        return cache[key]

    def _to_message(
        self,
        opened: dict[str, Any],
        *,
        space_id: Optional[str] = None,
        channel_id: Optional[int] = None,
    ) -> VerifiedMessage:
        author_hex = str(opened["author"])
        raw_bytes = _from_hex(str(opened["data"]))
        payload_bytes, parsed_text, reply_to, kind, meta = _parse_envelope(raw_bytes)
        return VerifiedMessage(
            id=str(opened["hash"]),
            author=_account_ss58(author_hex),
            author_hex=author_hex,
            signer=str(opened["signer"]),
            time_ms=int(opened["time"]),
            data=payload_bytes,
            space_id=space_id,
            channel_id=channel_id,
            reply_to=reply_to,
            kind=kind,
            meta=meta,
            _has_text=parsed_text is not None,
        )

    async def _stream_messages(
        self,
        flt: dict[str, Any],
        open_batch: Callable[[Sequence[str], dict[tuple[str, str], bool]], Any],
        *,
        reconnect: bool = True,
    ) -> AsyncIterator[LiveMessageEvent]:
        cache: dict[tuple[str, str], bool] = {}
        seen_order: deque[str] = deque()
        seen_set: set[str] = set()
        last_time_ms: Optional[int] = flt.get("since")
        backoff = 0.5
        attempt = 0

        def _remember(msg: VerifiedMessage) -> bool:
            nonlocal last_time_ms
            if msg.id in seen_set:
                return False
            seen_set.add(msg.id)
            seen_order.append(msg.id)
            if len(seen_order) > 2048:
                seen_set.discard(seen_order.popleft())
            if last_time_ms is None or msg.time_ms > last_time_ms:
                last_time_ms = msg.time_ms
            return True

        while True:
            cur_flt = dict(flt)
            if attempt > 0 and last_time_ms is not None:
                cur_flt["since"] = max(0, last_time_ms - 60_000)
            try:
                async for ev in self.subscribe_statements(cur_flt):
                    backoff = 0.5
                    if ev.kind == "page" and ev.page is not None:
                        msgs = [
                            m for m in await open_batch(ev.page.statements, cache) if _remember(m)
                        ]
                        if attempt == 0 or ev.page.truncated:
                            yield LiveMessageEvent(
                                kind="page",
                                page=MessagePage(
                                    messages=msgs,
                                    next_cursor=ev.page.next_cursor,
                                    truncated=ev.page.truncated,
                                ),
                            )
                        else:
                            for msg in reversed(msgs):
                                yield LiveMessageEvent(kind="message", message=msg)
                    elif ev.kind == "caughtUp":
                        yield LiveMessageEvent(kind="caughtUp", caught_up=ev.caught_up)
                    elif ev.kind == "statement" and ev.statement is not None:
                        for msg in await open_batch([ev.statement], cache):
                            if _remember(msg):
                                yield LiveMessageEvent(kind="message", message=msg)
                return
            except (asyncio.CancelledError, MessagingError, TypeError, ValueError, AttributeError):
                raise
            except Exception as err:
                if not reconnect or _is_permanent_rpc_error(err):
                    raise
                attempt += 1
                await asyncio.sleep(backoff)
                backoff = min(backoff * 2.0, 10.0)

    async def _open_public_batch(
        self,
        raws: Sequence[str],
        genesis: str,
        cache: dict[tuple[str, str], bool],
        *,
        expected_space: Optional[str] = None,
        expected_channels: Optional[set[int]] = None,
    ) -> list[VerifiedMessage]:
        out: list[VerifiedMessage] = []
        for raw in raws:
            try:
                ver = _call_core("statement.verify", {"genesis": genesis, "raw": raw})
            except MessagingError:
                continue
            scope = ver.get("scope") or {}
            if scope.get("kind") != "public" or ver.get("channel") is not None:
                continue
            sp, ch = str(scope["space"]), int(scope["channelId"])
            if expected_space is not None and sp != expected_space:
                continue
            if expected_channels is not None and ch not in expected_channels:
                continue
            if not await self._check_signer(str(ver["author"]), str(ver["signer"]), cache):
                continue
            out.append(self._to_message(ver, space_id=sp, channel_id=ch))
        return out

    async def _public_scopes(
        self, space: SpaceRef, channel_id: Optional[int], channels: Optional[Sequence[int]]
    ) -> tuple[str, list[int]]:
        space_hex = await self._resolve_space_id(space)
        if channels is not None:
            return space_hex, list(dict.fromkeys(int(c) for c in channels))
        if channel_id is not None:
            return space_hex, [int(channel_id)]
        for sp in await self.spaces():
            if sp.id == space_hex:
                return space_hex, [ch.id for ch in sp.channels]
        return space_hex, []

    # --- Public channels ------------------------------------------------------

    async def send_public(
        self,
        signer: Any,
        space: SpaceRef,
        data: Union[str, bytes, bytearray],
        *,
        channel_id: int = 0,
        reply_to: Optional[BytesLike] = None,
        kind: Optional[str] = None,
        meta: Optional[dict[str, Any]] = None,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "space": await self._resolve_space_id(space),
            "channelId": int(channel_id),
            "timeMs": self._next_time_ms(time_ms),
            "data": _payload_hex(data, reply_to=reply_to, kind=kind, meta=meta),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        built = _call_core("public.build_message", payload, kp)
        res = await self.submit_statement(built["raw"])
        _check_submit(res, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=res)

    async def read_public(
        self,
        space: SpaceRef = None,
        *,
        channel_id: Optional[int] = 0,
        channels: Optional[Sequence[int]] = None,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> MessagePage:
        space_hex, ch_ids = await self._public_scopes(space, channel_id, channels)
        if not ch_ids:
            return MessagePage(messages=[], next_cursor=None, truncated=False)
        eff_cursor = _eff_cursor(cursor, until)
        page = await self.read_statements(
            filter_scopes(
                [scope_public(space_hex, cid) for cid in ch_ids],
                authors=authors,
                since=since,
                cursor=eff_cursor,
                limit=limit,
            )
        )
        msgs = await self._open_public_batch(
            page.statements,
            await self.genesis_hash(),
            {},
            expected_space=space_hex,
            expected_channels=set(ch_ids),
        )
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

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
        space_hex, ch_ids = await self._public_scopes(space, channel_id, channels)
        if not ch_ids:
            return
        genesis = await self.genesis_hash()
        ch_set = set(ch_ids)
        flt = filter_scopes(
            [scope_public(space_hex, cid) for cid in ch_ids],
            authors=authors,
            since=since,
            limit=limit,
        )
        async for ev in self._stream_messages(
            flt,
            lambda raws, c: self._open_public_batch(
                raws, genesis, c, expected_space=space_hex, expected_channels=ch_set
            ),
        ):
            yield ev

    async def read_by_author(
        self,
        authors: Union[BytesLike, Sequence[BytesLike]],
        *,
        since: Optional[int] = None,
        until: Optional[int] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> MessagePage:
        eff_cursor = _eff_cursor(cursor, until)
        page = await self.read_statements(
            filter_authors(authors, since=since, cursor=eff_cursor, limit=limit)
        )
        msgs = await self._open_public_batch(page.statements, await self.genesis_hash(), {})
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def subscribe_by_author(
        self,
        authors: Union[BytesLike, Sequence[BytesLike]],
        *,
        since: Optional[int] = None,
        limit: int = 100,
    ) -> AsyncIterator[LiveMessageEvent]:
        genesis = await self.genesis_hash()
        flt = filter_authors(authors, since=since, limit=limit)
        async for ev in self._stream_messages(
            flt, lambda raws, c: self._open_public_batch(raws, genesis, c)
        ):
            yield ev

    # --- Public space moderation ----------------------------------------------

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
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "space": await self._resolve_space_id(space),
            "timeMs": self._next_time_ms(time_ms),
            "action": action,
        }
        if author is not None:
            payload["moderator"] = _account_hex(author)
        built = _call_core("public.build_mod_action", payload, kp)
        res = await self.submit_statement(built["raw"])
        _check_submit(res, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=res)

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
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> list[VerifiedModAction]:
        space_hex = await self._resolve_space_id(space)
        genesis = await self.genesis_hash()
        eff_cursor = _eff_cursor(cursor, until)
        page = await self.read_statements(
            filter_scopes(
                [scope_moderation(space_hex)], since=since, cursor=eff_cursor, limit=limit
            )
        )
        return await self._open_mod_batch(page.statements, genesis, space_hex, {})

    async def _open_mod_batch(
        self,
        raws: Sequence[str],
        genesis: str,
        space_hex: str,
        cache: dict[tuple[str, str], bool],
    ) -> list[VerifiedModAction]:
        out: list[VerifiedModAction] = []
        for raw in raws:
            try:
                opened = _call_core(
                    "public.open_mod_action", {"genesis": genesis, "raw": raw, "space": space_hex}
                )
            except MessagingError:
                continue
            if not await self._check_signer(str(opened["author"]), str(opened["signer"]), cache):
                continue
            author_hex = str(opened["author"])
            out.append(
                VerifiedModAction(
                    id=str(opened["hash"]),
                    author=_account_ss58(author_hex),
                    author_hex=author_hex,
                    signer=str(opened["signer"]),
                    time_ms=int(opened["time"]),
                    action=_format_mod_action(opened["action"]),
                )
            )
        return out

    async def active_bans(self, space: SpaceRef = None, *, limit: int = 500) -> list[str]:
        space_hex = await self._resolve_space_id(space)
        genesis = await self.genesis_hash()
        cache: dict[tuple[str, str], bool] = {}
        banned: list[str] = []
        cursor: Optional[tuple[int, str]] = None
        seen = 0
        while seen < limit:
            page = await self.read_statements(
                filter_scopes(
                    [scope_moderation(space_hex)], cursor=cursor, limit=min(limit - seen, 500)
                )
            )
            for item in await self._open_mod_batch(page.statements, genesis, space_hex, cache):
                seen += 1
                if item.action.get("kind") == "ban" and item.action.get("active"):
                    banned.append(str(item.action["account"]))
            if not page.truncated or page.next_cursor is None or page.next_cursor == cursor:
                break
            cursor = page.next_cursor
        return sorted(set(banned))

    # --- Universal direct messages --------------------------------------------

    async def send_dm(
        self,
        signer: Any,
        recipient: BytesLike,
        data: Union[str, bytes, bytearray],
        *,
        reply_to: Optional[BytesLike] = None,
        kind: Optional[str] = None,
        meta: Optional[dict[str, Any]] = None,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "recipient": await self.resolve_encryption_key(recipient),
            "timeMs": self._next_time_ms(time_ms),
            "data": _payload_hex(data, reply_to=reply_to, kind=kind, meta=meta),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        built = _call_core("dm.build_message", payload, kp)
        res = await self.submit_statement(built["raw"])
        _check_submit(res, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=res)

    async def _open_dm_batch(
        self,
        raws: Sequence[str],
        genesis: str,
        kp: Any,
        cache: dict[tuple[str, str], bool],
        *,
        outgoing_recipients: Sequence[str] = (),
        expected_incoming_author: Optional[str] = None,
        expected_outgoing_author: Optional[str] = None,
    ) -> list[VerifiedMessage]:
        me_pub = _account_hex(kp.ss58_address)
        out: list[VerifiedMessage] = []
        for raw in raws:
            opened: Optional[dict[str, Any]] = None
            from_incoming = False
            try:
                opened = _call_core("dm.open_message", {"genesis": genesis, "raw": raw}, kp)
                from_incoming = True
            except MessagingError:
                for recip in outgoing_recipients:
                    try:
                        cand = _call_core(
                            "dm.open_message",
                            {"genesis": genesis, "raw": raw, "recipient": recip},
                            kp,
                        )
                    except MessagingError:
                        continue
                    if str(cand["signer"]) == me_pub:
                        opened = cand
                        break
            if opened is None:
                continue
            author_hex = str(opened["author"])
            expected_author = (
                expected_incoming_author if from_incoming else expected_outgoing_author
            )
            if expected_author is not None and author_hex != expected_author:
                continue
            if not await self._check_signer(author_hex, str(opened["signer"]), cache):
                continue
            out.append(self._to_message(opened))
        return out

    async def _dm_filter(
        self, kp: Any, peer: Optional[BytesLike], author: Optional[BytesLike]
    ) -> tuple[
        str, list[dict[str, Any]], Optional[list[str]], list[str], Optional[str], Optional[str]
    ]:
        genesis = await self.genesis_hash()
        me_pub = _account_hex(kp.ss58_address)
        my_topic = _call_core("derive.dm_topic", {"genesis": genesis, "recipient": me_pub})["topic"]
        if peer is None:
            return genesis, [scope_private(my_topic)], None, [], None, None
        me_author = _account_hex(author) if author is not None else me_pub
        peer_hex = _account_hex(peer)
        peer_target = await self.resolve_encryption_key(peer_hex)
        peer_topic = _call_core("derive.dm_topic", {"genesis": genesis, "recipient": peer_target})[
            "topic"
        ]
        scopes = [scope_private(my_topic)]
        if peer_topic != my_topic:
            scopes.append(scope_private(peer_topic))
        return (
            genesis,
            scopes,
            list(dict.fromkeys([me_author, peer_hex])),
            [peer_target],
            peer_hex,
            me_author,
        )

    async def read_inbox(
        self,
        signer: Any,
        *,
        since: Optional[int] = None,
        until: Optional[int] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
        use_hotkey: bool = False,
    ) -> MessagePage:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis, scopes, _, _, _, _ = await self._dm_filter(kp, None, None)
        eff_cursor = _eff_cursor(cursor, until)
        page = await self.read_statements(
            filter_scopes(scopes, since=since, cursor=eff_cursor, limit=limit)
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
        genesis, scopes, _, _, _, _ = await self._dm_filter(kp, None, None)
        async for ev in self._stream_messages(
            filter_scopes(scopes, since=since, limit=limit),
            lambda raws, c: self._open_dm_batch(raws, genesis, kp, c),
        ):
            yield ev

    async def read_dm(
        self,
        signer: Any,
        peer: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
        use_hotkey: bool = False,
    ) -> MessagePage:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis, scopes, authors, recips, exp_in, exp_out = await self._dm_filter(kp, peer, author)
        eff_cursor = _eff_cursor(cursor, until)
        page = await self.read_statements(
            filter_scopes(scopes, authors=authors, since=since, cursor=eff_cursor, limit=limit)
        )
        msgs = await self._open_dm_batch(
            page.statements,
            genesis,
            kp,
            {},
            outgoing_recipients=recips,
            expected_incoming_author=exp_in,
            expected_outgoing_author=exp_out,
        )
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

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
        genesis, scopes, authors, recips, exp_in, exp_out = await self._dm_filter(kp, peer, author)
        async for ev in self._stream_messages(
            filter_scopes(scopes, authors=authors, since=since, limit=limit),
            lambda raws, c: self._open_dm_batch(
                raws,
                genesis,
                kp,
                c,
                outgoing_recipients=recips,
                expected_incoming_author=exp_in,
                expected_outgoing_author=exp_out,
            ),
        ):
            yield ev

    # --- Symmetric-key encrypted private groups -------------------------------

    async def create_group(self) -> GroupInfo:
        """Generate a new 32-byte symmetric private group key and its derived topic."""
        res = _call_core("group.create", {"genesis": await self.genesis_hash()})
        return GroupInfo(group_key=str(res["groupKey"]), topic=str(res["topic"]))

    async def group_topic(self, group_key: Union[BytesLike, GroupInfo]) -> str:
        res = _call_core(
            "group.topic",
            {
                "genesis": await self.genesis_hash(),
                "groupKey": _group_key_hex(group_key),
            },
        )
        return str(res["topic"])

    async def invite_group(
        self,
        signer: Any,
        recipient: BytesLike,
        group_key: Union[BytesLike, GroupInfo],
        *,
        name: Optional[str] = None,
        author: Optional[BytesLike] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Share a private group key with ``recipient`` over an encrypted DM."""
        key_hex = _group_key_hex(group_key)
        body: dict[str, Any] = {"type": "group_invite", "groupKey": key_hex}
        if name is not None:
            body["name"] = name
        return await self.send_dm(
            signer,
            recipient,
            json.dumps(body, separators=(",", ":")),
            author=author,
            use_hotkey=use_hotkey,
            check=check,
        )

    async def send_group(
        self,
        signer: Any,
        group_key: Union[BytesLike, GroupInfo],
        data: Union[str, bytes, bytearray],
        *,
        reply_to: Optional[BytesLike] = None,
        kind: Optional[str] = None,
        meta: Optional[dict[str, Any]] = None,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "groupKey": _group_key_hex(group_key),
            "timeMs": self._next_time_ms(time_ms),
            "data": _payload_hex(data, reply_to=reply_to, kind=kind, meta=meta),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        built = _call_core("group.build_message", payload, kp)
        res = await self.submit_statement(built["raw"])
        _check_submit(res, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=res)

    async def _open_group_batch(
        self,
        raws: Sequence[str],
        genesis: str,
        key_hex: str,
        cache: dict[tuple[str, str], bool],
    ) -> list[VerifiedMessage]:
        out: list[VerifiedMessage] = []
        for raw in raws:
            try:
                opened = _call_core(
                    "group.open_message", {"genesis": genesis, "groupKey": key_hex, "raw": raw}
                )
            except MessagingError:
                continue
            if not await self._check_signer(str(opened["author"]), str(opened["signer"]), cache):
                continue
            out.append(self._to_message(opened))
        return out

    async def read_group(
        self,
        group_key: Union[BytesLike, GroupInfo],
        *,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> MessagePage:
        genesis = await self.genesis_hash()
        key_hex = _group_key_hex(group_key)
        topic = await self.group_topic(key_hex)
        eff_cursor = _eff_cursor(cursor, until)
        page = await self.read_statements(
            filter_scopes(
                [scope_private(topic)], authors=authors, since=since, cursor=eff_cursor, limit=limit
            )
        )
        msgs = await self._open_group_batch(page.statements, genesis, key_hex, {})
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def subscribe_group(
        self,
        group_key: Union[BytesLike, GroupInfo],
        *,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        limit: int = 100,
    ) -> AsyncIterator[LiveMessageEvent]:
        genesis = await self.genesis_hash()
        key_hex = _group_key_hex(group_key)
        topic = await self.group_topic(key_hex)
        flt = filter_scopes([scope_private(topic)], authors=authors, since=since, limit=limit)
        async for ev in self._stream_messages(
            flt, lambda raws, c: self._open_group_batch(raws, genesis, key_hex, c)
        ):
            yield ev

    # --- Replaceable slot records, self-sync, profiles & chat-UI helpers ------

    @staticmethod
    def slot_id(name_or_hex: BytesLike) -> str:
        """Deterministic 32-byte slot ID from a UTF-8 slot name (or pass-through 32-byte hex)."""
        if isinstance(name_or_hex, (bytes, bytearray)):
            return _to_hex(name_or_hex, expected_len=32, label="slot")
        s = name_or_hex.strip()
        if s.startswith(("0x", "0X")) and len(s) == 66:
            try:
                return _to_hex(s, expected_len=32, label="slot")
            except ValueError:
                pass
        return str(_call_core("derive.topic", {"kind": "slot", "name": s})["hash"])

    async def _derived_topic(self, kind: str, **kwargs: str) -> str:
        return str(
            _call_core(
                "derive.topic",
                {"kind": kind, "genesis": await self.genesis_hash(), **kwargs},
            )["hash"]
        )

    async def put_record(
        self,
        signer: Any,
        topic: BytesLike,
        slot: BytesLike,
        data: Union[str, bytes, bytearray],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Store or replace a 64 KiB slotted record under ``Scope::Private { topic }``."""
        built = await self.sign_raw_statement(
            signer,
            scope_private(topic),
            data,
            author=author,
            channel=self.slot_id(slot),
            time_ms=time_ms,
            use_hotkey=use_hotkey,
        )
        res = await self.submit_statement(built["raw"])
        _check_submit(res, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=res)

    def _to_record(self, verified: dict[str, Any], fallback_slot: str = "") -> VerifiedRecord:
        author_hex = str(verified["author"])
        return VerifiedRecord(
            id=str(verified["hash"]),
            author=_account_ss58(author_hex),
            author_hex=author_hex,
            signer=str(verified["signer"]),
            slot=str(verified.get("channel") or fallback_slot),
            time_ms=int(verified["time"]),
            data=_from_hex(str(verified["data"])),
        )

    async def read_records(
        self,
        topic: BytesLike,
        *,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        slot: Optional[BytesLike] = None,
        limit: int = 100,
    ) -> list[VerifiedRecord]:
        """Read latest verified replaceable records from ``Scope::Private { topic }``."""
        genesis = await self.genesis_hash()
        want_topic = _to_hex(topic, expected_len=32, label="topic")
        want_slot = self.slot_id(slot) if slot is not None else None
        allowed_authors = set(_normalize_authors(authors)) if authors is not None else None
        cache: dict[tuple[str, str], bool] = {}
        latest: dict[tuple[str, str], VerifiedRecord] = {}
        cursor: Optional[tuple[int, str]] = None
        scanned = 0
        max_scan = max(limit, 512) if want_slot is not None else limit
        while scanned < max_scan:
            page_limit = min(limit, max_scan - scanned)
            page = await self.read_statements(
                filter_scopes(
                    [scope_private(want_topic)], authors=authors, cursor=cursor, limit=page_limit
                )
            )
            scanned += len(page.statements)
            for raw in page.statements:
                try:
                    ver = _call_core("statement.verify", {"genesis": genesis, "raw": raw})
                except MessagingError:
                    continue
                scope = ver.get("scope") or {}
                if scope.get("kind") != "private" or str(scope.get("topic")) != want_topic:
                    continue
                ch = ver.get("channel")
                if ch is None or (want_slot is not None and str(ch) != want_slot):
                    continue
                author_hex, signer_hex = str(ver["author"]), str(ver["signer"])
                if allowed_authors is not None and author_hex not in allowed_authors:
                    continue
                if not await self._check_signer(author_hex, signer_hex, cache):
                    continue
                rec = self._to_record(ver, str(ch))
                key = (author_hex, rec.slot)
                prev = latest.get(key)
                if prev is None or (rec.time_ms, rec.id) > (prev.time_ms, prev.id):
                    latest[key] = rec
            if want_slot is None or latest or not page.truncated or page.next_cursor is None:
                break
            if cursor is not None and page.next_cursor == cursor:
                break
            cursor = page.next_cursor
        return sorted(latest.values(), key=lambda r: (r.time_ms, r.id), reverse=True)

    async def put_self_record(
        self,
        signer: Any,
        slot: BytesLike,
        data: Union[str, bytes, bytearray],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Store or replace an encrypted self-synced record readable only by ``signer``."""
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "slot": self.slot_id(slot),
            "timeMs": self._next_time_ms(time_ms),
            "data": _payload_hex(data),
        }
        if author is not None:
            payload["author"] = _account_hex(author)
        built = _call_core("record.build_self", payload, kp)
        res = await self.submit_statement(built["raw"])
        _check_submit(res, built["hash"], check)
        return SentStatement(id=built["hash"], raw=built["raw"], result=res)

    async def read_self_record(
        self,
        signer: Any,
        slot: BytesLike,
        *,
        author: Optional[BytesLike] = None,
        use_hotkey: bool = False,
    ) -> Optional[VerifiedRecord]:
        """Decrypt the latest self-synced record for ``slot``."""
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        genesis = await self.genesis_hash()
        want_slot = self.slot_id(slot)
        me_pub = _account_hex(kp.ss58_address)
        topic = await self._derived_topic("selfRecord", account=me_pub)
        auth_hex = _account_hex(author if author is not None else kp.ss58_address)
        page = await self.read_statements(
            filter_scopes([scope_private(topic)], authors=[auth_hex], limit=50)
        )
        cache: dict[tuple[str, str], bool] = {}
        best: Optional[VerifiedRecord] = None
        for raw in page.statements:
            try:
                opened = _call_core(
                    "record.open_self",
                    {"genesis": genesis, "raw": raw, "slot": want_slot},
                    kp,
                )
            except MessagingError:
                continue
            a_hex, s_hex = str(opened["author"]), str(opened["signer"])
            if a_hex != auth_hex or s_hex != me_pub:
                continue
            if not await self._check_signer(a_hex, s_hex, cache):
                continue
            rec = self._to_record(opened, want_slot)
            if best is None or (rec.time_ms, rec.id) > (best.time_ms, best.id):
                best = rec
        return best

    async def save_groups(
        self,
        signer: Any,
        groups: dict[str, Union[BytesLike, GroupInfo]],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Persist a ``{name: group_key_hex}`` map into your encrypted ``groups`` self-sync slot."""
        normalized = {str(name): _group_key_hex(key) for name, key in groups.items()}
        return await self.put_self_record(
            signer,
            "groups",
            json.dumps({"v": 1, "groups": normalized}, separators=(",", ":")),
            author=author,
            time_ms=time_ms,
            use_hotkey=use_hotkey,
            check=check,
        )

    async def load_groups(
        self,
        signer: Any,
        *,
        author: Optional[BytesLike] = None,
        use_hotkey: bool = False,
    ) -> dict[str, str]:
        """Load the ``{name: group_key_hex}`` map from your encrypted ``groups`` self-sync slot."""
        rec = await self.read_self_record(signer, "groups", author=author, use_hotkey=use_hotkey)
        if rec is None:
            return {}
        if not isinstance(rec.json, dict) or not isinstance(rec.json.get("groups"), dict):
            raise MessagingError("corrupted groups self-sync record", kind="invalid_payload")
        out: dict[str, str] = {}
        for name, key in rec.json["groups"].items():
            if isinstance(name, str) and isinstance(key, str):
                try:
                    out[name] = _to_hex(key, expected_len=32, label="group_key")
                except ValueError:
                    continue
        return out

    async def set_profile(
        self,
        signer: Any,
        profile: dict[str, Any],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Publish a replaceable public profile / agent card (e.g. ``{"name", "bio", "url"}``)."""
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        acc_hex = _account_hex(author if author is not None else kp.ss58_address)
        topic = await self._derived_topic("profile", account=acc_hex)
        return await self.put_record(
            signer,
            topic,
            "profile",
            json.dumps(profile, separators=(",", ":")),
            author=author,
            time_ms=time_ms,
            use_hotkey=use_hotkey,
            check=check,
        )

    async def get_profile(self, account: BytesLike) -> Optional[dict[str, Any]]:
        """Read ``account``'s latest verified profile / agent card, or ``None``."""
        acc_hex = _account_hex(account)
        topic = await self._derived_topic("profile", account=acc_hex)
        recs = await self.read_records(topic, authors=[acc_hex], slot="profile", limit=4)
        return recs[0].json if recs and isinstance(recs[0].json, dict) else None

    async def pin_message(
        self,
        signer: Any,
        space: SpaceRef,
        message_id: BytesLike,
        *,
        channel_id: int = 0,
        note: Optional[str] = None,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Pin a message in a public channel's replaceable metadata slot (for owner/moderators)."""
        space_hex = await self._resolve_space_id(space)
        topic = await self._derived_topic("spaceMeta", space=space_hex)
        body: dict[str, Any] = {
            "messageId": _to_hex(message_id, expected_len=32, label="message_id"),
            "channelId": int(channel_id),
        }
        if note is not None:
            body["note"] = note
        return await self.put_record(
            signer,
            topic,
            f"pin:{int(channel_id)}",
            json.dumps(body, separators=(",", ":")),
            author=author,
            time_ms=time_ms,
            use_hotkey=use_hotkey,
            check=check,
        )

    async def get_pin(self, space: SpaceRef, *, channel_id: int = 0) -> Optional[dict[str, Any]]:
        """Read the latest pin by an active owner or moderator of ``space`` for ``channel_id``."""
        space_hex = await self._resolve_space_id(space)
        allowed: list[str] = []
        for sp in await self.spaces():
            if sp.id == space_hex:
                if sp.owner:
                    allowed.append(sp.owner)
                allowed.extend(sp.moderators)
                break
        if not allowed:
            return None
        topic = await self._derived_topic("spaceMeta", space=space_hex)
        recs = await self.read_records(
            topic, authors=list(dict.fromkeys(allowed)), slot=f"pin:{int(channel_id)}", limit=16
        )
        if not recs or not isinstance(recs[0].json, dict):
            return None
        return {**recs[0].json, "pinnedBy": recs[0].author, "timeMs": recs[0].time_ms}

    async def list_conversations(
        self,
        signer: Any,
        *,
        limit: int = 200,
        use_hotkey: bool = False,
    ) -> list[ConversationSummary]:
        """Group recent incoming DMs by peer, sorted newest-first."""
        page = await self.read_inbox(signer, limit=limit, use_hotkey=use_hotkey)
        grouped: dict[str, list[VerifiedMessage]] = {}
        for msg in page.messages:
            grouped.setdefault(msg.author_hex, []).append(msg)
        out = [
            ConversationSummary(
                peer=msgs[0].author,
                peer_hex=peer_hex,
                last_message=max(msgs, key=lambda m: (m.time_ms, m.id)),
                message_count=len(msgs),
            )
            for peer_hex, msgs in grouped.items()
        ]
        out.sort(key=lambda c: (c.last_message.time_ms, c.last_message.id), reverse=True)
        return out

    async def resolve_authors(self, accounts: Sequence[BytesLike]) -> dict[str, AuthorProfile]:
        """Batch-resolve display names, profiles, and subnet owner/moderator roles."""
        unique_hex = list(dict.fromkeys(_account_hex(a) for a in accounts))
        if not unique_hex:
            return {}
        spaces_list = await self.spaces()
        owned: dict[str, list[int]] = {}
        moderated: dict[str, list[Optional[int]]] = {}
        for sp in spaces_list:
            if sp.owner and sp.netuid is not None:
                owned.setdefault(_account_hex(sp.owner), []).append(sp.netuid)
            for mod in sp.moderators:
                moderated.setdefault(_account_hex(mod), []).append(sp.netuid)
        profiles = await asyncio.gather(*(self.get_profile(a) for a in unique_hex))
        result: dict[str, AuthorProfile] = {}
        for acc_hex, prof in zip(unique_hex, profiles):
            ss58 = _account_ss58(acc_hex)
            name = (
                (prof.get("name") or prof.get("display_name")) if isinstance(prof, dict) else None
            )
            bio = prof.get("bio") if isinstance(prof, dict) else None
            if not name:
                try:
                    ident = await self._client._substrate.query(
                        "SubtensorModule", "IdentitiesV2", [ss58]
                    )
                    if isinstance(ident, dict) and ident.get("name"):
                        raw_name = ident["name"]
                        name = (
                            bytes(raw_name).decode("utf-8", errors="ignore")
                            if isinstance(raw_name, (bytes, bytearray, list))
                            else str(raw_name)
                        ) or None
                except Exception:
                    pass
            result[ss58] = AuthorProfile(
                account=ss58,
                account_hex=acc_hex,
                display_name=name if isinstance(name, str) and name else None,
                bio=bio if isinstance(bio, str) and bio else None,
                owned_subnets=tuple(sorted(set(owned.get(acc_hex, ())))),
                moderated_subnets=tuple(moderated.get(acc_hex, ())),
                profile=prof,
            )
        return result
