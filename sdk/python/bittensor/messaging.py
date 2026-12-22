"""Off-chain account messaging over Subtensor's chain-gated statement store."""

from __future__ import annotations

import json
import time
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
SpaceRef = Union[BytesLike, int, None]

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


def _payload_hex(data: Union[str, bytes, bytearray]) -> str:
    raw = data.encode("utf-8") if isinstance(data, str) else bytes(data)
    return "0x" + raw.hex()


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

    async def genesis_hash(self) -> str:
        if self._genesis_hash is None:
            self._genesis_hash = _to_hex(
                await self._client._substrate.block_hash(0), expected_len=32, label="genesis"
            )
        return self._genesis_hash

    async def _resolve_space_id(self, space: SpaceRef) -> str:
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
        self, account: BytesLike, netuid: Optional[int] = None, channel_id: int = 0
    ) -> bool:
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
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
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
        return VerifiedMessage(
            id=str(opened["hash"]),
            author=_account_ss58(author_hex),
            author_hex=author_hex,
            signer=str(opened["signer"]),
            time_ms=int(opened["time"]),
            data=_from_hex(str(opened["data"])),
            space_id=space_id,
            channel_id=channel_id,
        )

    async def _stream_messages(
        self,
        flt: dict[str, Any],
        open_batch: Callable[[Sequence[str], dict[tuple[str, str], bool]], Any],
    ) -> AsyncIterator[LiveMessageEvent]:
        cache: dict[tuple[str, str], bool] = {}
        async for ev in self.subscribe_statements(flt):
            if ev.kind == "page" and ev.page is not None:
                msgs = await open_batch(ev.page.statements, cache)
                yield LiveMessageEvent(
                    kind="page",
                    page=MessagePage(
                        messages=msgs,
                        next_cursor=ev.page.next_cursor,
                        truncated=ev.page.truncated,
                    ),
                )
            elif ev.kind == "caughtUp":
                yield LiveMessageEvent(kind="caughtUp", caught_up=ev.caught_up)
            elif ev.kind == "statement" and ev.statement is not None:
                for msg in await open_batch([ev.statement], cache):
                    yield LiveMessageEvent(kind="message", message=msg)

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
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
            "data": _payload_hex(data),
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
        eff_cursor = (
            cursor
            if cursor is not None
            else ((int(until), "0x" + "ff" * 32) if until is not None else None)
        )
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
        eff_cursor = (
            cursor
            if cursor is not None
            else ((int(until), "0x" + "ff" * 32) if until is not None else None)
        )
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
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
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
        eff_cursor = (
            cursor
            if cursor is not None
            else ((int(until), "0x" + "ff" * 32) if until is not None else None)
        )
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
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "recipient": await self.resolve_encryption_key(recipient),
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
            "data": _payload_hex(data),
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
    ) -> list[VerifiedMessage]:
        me_pub = _account_hex(kp.ss58_address)
        out: list[VerifiedMessage] = []
        for raw in raws:
            opened: Optional[dict[str, Any]] = None
            try:
                opened = _call_core("dm.open_message", {"genesis": genesis, "raw": raw}, kp)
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
            if not await self._check_signer(str(opened["author"]), str(opened["signer"]), cache):
                continue
            out.append(self._to_message(opened))
        return out

    async def _dm_filter(
        self, kp: Any, peer: Optional[BytesLike], author: Optional[BytesLike]
    ) -> tuple[str, list[dict[str, Any]], Optional[list[str]], list[str]]:
        genesis = await self.genesis_hash()
        me_pub = _account_hex(kp.ss58_address)
        my_topic = _call_core("derive.dm_topic", {"genesis": genesis, "recipient": me_pub})["topic"]
        if peer is None:
            return genesis, [scope_private(my_topic)], None, []
        me_author = _account_hex(author) if author is not None else me_pub
        peer_hex = _account_hex(peer)
        peer_target = await self.resolve_encryption_key(peer_hex)
        peer_topic = _call_core("derive.dm_topic", {"genesis": genesis, "recipient": peer_target})[
            "topic"
        ]
        scopes = [scope_private(my_topic)]
        if peer_topic != my_topic:
            scopes.append(scope_private(peer_topic))
        return genesis, scopes, list(dict.fromkeys([me_author, peer_hex])), [peer_target]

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
        genesis, scopes, _, _ = await self._dm_filter(kp, None, None)
        eff_cursor = (
            cursor
            if cursor is not None
            else ((int(until), "0x" + "ff" * 32) if until is not None else None)
        )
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
        genesis, scopes, _, _ = await self._dm_filter(kp, None, None)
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
        genesis, scopes, authors, recips = await self._dm_filter(kp, peer, author)
        eff_cursor = (
            cursor
            if cursor is not None
            else ((int(until), "0x" + "ff" * 32) if until is not None else None)
        )
        page = await self.read_statements(
            filter_scopes(scopes, authors=authors, since=since, cursor=eff_cursor, limit=limit)
        )
        msgs = await self._open_dm_batch(
            page.statements, genesis, kp, {}, outgoing_recipients=recips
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
        genesis, scopes, authors, recips = await self._dm_filter(kp, peer, author)
        async for ev in self._stream_messages(
            filter_scopes(scopes, authors=authors, since=since, limit=limit),
            lambda raws, c: self._open_dm_batch(raws, genesis, kp, c, outgoing_recipients=recips),
        ):
            yield ev

    # --- Symmetric-key encrypted private groups -------------------------------

    async def create_group(self) -> GroupInfo:
        """Generate a new 32-byte symmetric private group key and its derived topic."""
        res = _call_core("group.create", {"genesis": await self.genesis_hash()})
        return GroupInfo(group_key=str(res["groupKey"]), topic=str(res["topic"]))

    async def group_topic(self, group_key: BytesLike) -> str:
        res = _call_core(
            "group.topic",
            {
                "genesis": await self.genesis_hash(),
                "groupKey": _to_hex(group_key, expected_len=32, label="group_key"),
            },
        )
        return str(res["topic"])

    async def invite_group(
        self,
        signer: Any,
        recipient: BytesLike,
        group_key: BytesLike,
        *,
        name: Optional[str] = None,
        author: Optional[BytesLike] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        """Share a private group key with ``recipient`` over an encrypted DM."""
        key_hex = _to_hex(group_key, expected_len=32, label="group_key")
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
        group_key: BytesLike,
        data: Union[str, bytes, bytearray],
        *,
        author: Optional[BytesLike] = None,
        time_ms: Optional[int] = None,
        use_hotkey: bool = False,
        check: bool = True,
    ) -> SentStatement:
        kp = _resolve_keypair(signer, use_hotkey=use_hotkey)
        payload: dict[str, Any] = {
            "genesis": await self.genesis_hash(),
            "groupKey": _to_hex(group_key, expected_len=32, label="group_key"),
            "timeMs": _now_ms() if time_ms is None else int(time_ms),
            "data": _payload_hex(data),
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
        group_key: BytesLike,
        *,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        until: Optional[int] = None,
        cursor: Optional[tuple[int, BytesLike]] = None,
        limit: int = 100,
    ) -> MessagePage:
        genesis = await self.genesis_hash()
        key_hex = _to_hex(group_key, expected_len=32, label="group_key")
        topic = await self.group_topic(key_hex)
        eff_cursor = (
            cursor
            if cursor is not None
            else ((int(until), "0x" + "ff" * 32) if until is not None else None)
        )
        page = await self.read_statements(
            filter_scopes(
                [scope_private(topic)], authors=authors, since=since, cursor=eff_cursor, limit=limit
            )
        )
        msgs = await self._open_group_batch(page.statements, genesis, key_hex, {})
        return MessagePage(messages=msgs, next_cursor=page.next_cursor, truncated=page.truncated)

    async def subscribe_group(
        self,
        group_key: BytesLike,
        *,
        authors: Optional[Union[BytesLike, Sequence[BytesLike]]] = None,
        since: Optional[int] = None,
        limit: int = 100,
    ) -> AsyncIterator[LiveMessageEvent]:
        genesis = await self.genesis_hash()
        key_hex = _to_hex(group_key, expected_len=32, label="group_key")
        topic = await self.group_topic(key_hex)
        flt = filter_scopes([scope_private(topic)], authors=authors, since=since, limit=limit)
        async for ev in self._stream_messages(
            flt, lambda raws, c: self._open_group_batch(raws, genesis, key_hex, c)
        ):
            yield ev
