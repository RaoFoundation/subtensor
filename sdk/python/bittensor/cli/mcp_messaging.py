"""Minimal stdlib MCP stdio server (2024-11-05) over Bittensor account messaging."""

from __future__ import annotations

import asyncio
import json
import sys
from typing import Any, Optional

from .. import config as cfg
from ..messaging import MessagingError, VerifiedMessage

PROTOCOL_VERSION = "2024-11-05"

_CURSOR_SCHEMA: dict[str, Any] = {
    "type": "array",
    "description": "Pagination cursor [time_ms, id_hex] from previous next_cursor.",
    "minItems": 2,
    "maxItems": 2,
}

_READ_TOOLS: list[dict[str, Any]] = [
    {
        "name": "msg_status",
        "description": "Show node statement-store retention, catch-up state, and account quota.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "account": {"type": "string", "description": "Optional SS58 or 0x account."}
            },
        },
    },
    {
        "name": "msg_spaces",
        "description": "List public messaging spaces, channels, post rules, and moderators.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "msg_read",
        "description": "Read public channel messages, or public posts by an author.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "netuid": {
                    "type": ["integer", "null"],
                    "description": "Subnet ID, or null for the global general space.",
                },
                "channel_id": {"type": "integer", "default": 0, "description": "Channel index."},
                "from_account": {
                    "type": "string",
                    "description": "Filter by author SS58 or 0x (all spaces if netuid omitted).",
                },
                "since": {"type": "integer", "description": "Unix ms lower bound."},
                "cursor": _CURSOR_SCHEMA,
                "limit": {"type": "integer", "default": 50, "description": "Max messages."},
            },
        },
    },
    {
        "name": "msg_inbox",
        "description": "Read incoming encrypted DMs, or a two-way DM thread with a peer.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "peer": {
                    "type": "string",
                    "description": "Optional peer SS58 or 0x for two-way thread.",
                },
                "since": {"type": "integer", "description": "Unix ms lower bound."},
                "cursor": _CURSOR_SCHEMA,
                "limit": {"type": "integer", "default": 50, "description": "Max messages."},
            },
        },
    },
    {
        "name": "msg_conversations",
        "description": "List recent incoming encrypted DM conversations grouped by peer.",
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "default": 200}},
        },
    },
    {
        "name": "msg_group_list",
        "description": "List saved private groups from local config.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "msg_group_read",
        "description": "Read encrypted messages from a private group (by saved name or 0x key).",
        "inputSchema": {
            "type": "object",
            "required": ["group"],
            "properties": {
                "group": {"type": "string", "description": "Saved group name or 32-byte 0x key."},
                "since": {"type": "integer", "description": "Unix ms lower bound."},
                "cursor": _CURSOR_SCHEMA,
                "limit": {"type": "integer", "default": 50, "description": "Max messages."},
            },
        },
    },
    {
        "name": "msg_profile_get",
        "description": "Read an account's replaceable profile / agent card and on-chain roles.",
        "inputSchema": {
            "type": "object",
            "required": ["account"],
            "properties": {"account": {"type": "string", "description": "Account SS58 or 0x."}},
        },
    },
]

_WRITE_TOOLS: list[dict[str, Any]] = [
    {
        "name": "msg_send",
        "description": "Post a message to a public space channel.",
        "inputSchema": {
            "type": "object",
            "required": ["message"],
            "properties": {
                "message": {"type": "string"},
                "netuid": {"type": ["integer", "null"], "description": "Subnet ID or null."},
                "channel_id": {"type": "integer", "default": 0},
                "reply_to": {"type": "string", "description": "Optional 0x statement ID."},
                "meta": {"type": "object", "description": "Optional structured metadata object."},
            },
        },
    },
    {
        "name": "msg_dm",
        "description": "Send an end-to-end encrypted direct message.",
        "inputSchema": {
            "type": "object",
            "required": ["recipient", "message"],
            "properties": {
                "recipient": {"type": "string", "description": "Recipient SS58 or 0x account."},
                "message": {"type": "string"},
                "reply_to": {"type": "string", "description": "Optional 0x statement ID."},
                "meta": {"type": "object"},
            },
        },
    },
    {
        "name": "msg_group_send",
        "description": "Post an encrypted message to a private group (by saved name or 0x key).",
        "inputSchema": {
            "type": "object",
            "required": ["group", "message"],
            "properties": {
                "group": {"type": "string"},
                "message": {"type": "string"},
                "reply_to": {"type": "string"},
                "meta": {"type": "object"},
            },
        },
    },
    {
        "name": "msg_profile_set",
        "description": "Publish or update this account's replaceable profile / agent card.",
        "inputSchema": {
            "type": "object",
            "required": ["profile"],
            "properties": {
                "profile": {
                    "type": "object",
                    "description": "JSON object (e.g. {name, bio, capabilities, url}).",
                }
            },
        },
    },
]


def _serialize_msg(m: VerifiedMessage) -> dict[str, Any]:
    out: dict[str, Any] = {
        "id": m.id,
        "author": m.author,
        "time_ms": m.time_ms,
        "text": m.text,
    }
    if m.text is None and m.data:
        out["data_hex"] = "0x" + m.data.hex()
    if m.space_id is not None:
        out["space_id"] = m.space_id
    if m.channel_id is not None:
        out["channel_id"] = m.channel_id
    if m.reply_to is not None:
        out["reply_to"] = m.reply_to
    if m.kind is not None:
        out["kind"] = m.kind
    if m.meta is not None:
        out["meta"] = m.meta
    return out


def _resolve_group_key(group: str) -> str:
    entry = cfg.get_group(group)
    if entry and isinstance(entry.get("key"), str):
        return entry["key"]
    s = group.strip()
    raw = s[2:] if s.startswith(("0x", "0X")) else s
    if len(raw) == 64:
        try:
            bytes.fromhex(raw)
            return "0x" + raw.lower()
        except ValueError:
            pass
    raise MessagingError(f"unknown group {group!r}; pass a saved group name or 32-byte 0x key")


def _require_str(args: dict[str, Any], field: str) -> str:
    val = args.get(field)
    if not isinstance(val, str):
        raise MessagingError(f"missing or invalid required string parameter {field!r}", kind="type")
    return val


def _parse_cursor(raw: Any) -> Optional[tuple[int, str]]:
    if raw is None:
        return None
    if isinstance(raw, (list, tuple)) and len(raw) == 2 and isinstance(raw[1], str):
        return (int(raw[0]), raw[1])
    raise MessagingError("cursor must be a [time_ms, id_hex] pair", kind="type")


async def _dispatch_tool(
    client: Any,
    name: str,
    args: dict[str, Any],
    *,
    keypair: Any,
    author: Optional[str],
    read_only: bool,
) -> Any:
    m = client.messaging
    if name == "msg_status":
        acc = args.get("account") or (author or (keypair.ss58_address if keypair else None))
        st = await m.status(acc)
        out: dict[str, Any] = {
            "archive": st.archive,
            "caught_up": st.caught_up,
            "retention_ms": st.retention_ms,
        }
        if st.account is not None:
            out["account"] = {
                "address": acc,
                "used_bytes": st.account.used_bytes,
                "budget_bytes": st.account.budget_bytes,
                "remaining_bytes": st.account.remaining_bytes,
            }
        return out

    if name == "msg_spaces":
        return [
            {
                "netuid": sp.netuid,
                "id": sp.id,
                "owner": sp.owner,
                "moderators": list(sp.moderators),
                "channels": [{"id": c.id, "name": c.name, "post": c.post} for c in sp.channels],
            }
            for sp in await m.spaces()
        ]

    if name == "msg_read":
        limit = int(args.get("limit", 50))
        since = args.get("since")
        cursor = _parse_cursor(args.get("cursor"))
        from_acc = args.get("from_account")
        has_space = "netuid" in args or "channel_id" in args
        if from_acc and not has_space:
            page = await m.read_by_author([from_acc], since=since, cursor=cursor, limit=limit)
        else:
            page = await m.read_public(
                args.get("netuid"),
                channel_id=int(args.get("channel_id", 0)),
                authors=[from_acc] if from_acc else None,
                since=since,
                cursor=cursor,
                limit=limit,
            )
        return {
            "messages": [_serialize_msg(msg) for msg in page.messages],
            "next_cursor": page.next_cursor,
            "truncated": page.truncated,
        }

    if name == "msg_inbox":
        if keypair is None:
            raise MessagingError("wallet signer is required for msg_inbox")
        limit = int(args.get("limit", 50))
        since = args.get("since")
        cursor = _parse_cursor(args.get("cursor"))
        peer = args.get("peer")
        page = (
            await m.read_dm(keypair, peer, author=author, since=since, cursor=cursor, limit=limit)
            if peer
            else await m.read_inbox(keypair, since=since, cursor=cursor, limit=limit)
        )
        return {
            "messages": [_serialize_msg(msg) for msg in page.messages],
            "next_cursor": page.next_cursor,
            "truncated": page.truncated,
        }

    if name == "msg_conversations":
        if keypair is None:
            raise MessagingError("wallet signer is required for msg_conversations")
        convs = await m.list_conversations(keypair, limit=int(args.get("limit", 200)))
        return [
            {
                "peer": c.peer,
                "message_count": c.message_count,
                "last_message": _serialize_msg(c.last_message),
            }
            for c in convs
        ]

    if name == "msg_group_list":
        return [{"name": e.get("name"), "topic": e.get("topic")} for e in cfg.load_groups()]

    if name == "msg_group_read":
        key_hex = _resolve_group_key(_require_str(args, "group"))
        page = await m.read_group(
            key_hex,
            since=args.get("since"),
            cursor=_parse_cursor(args.get("cursor")),
            limit=int(args.get("limit", 50)),
        )
        return {
            "messages": [_serialize_msg(msg) for msg in page.messages],
            "next_cursor": page.next_cursor,
            "truncated": page.truncated,
        }

    if name == "msg_profile_get":
        resolved = await m.resolve_authors([_require_str(args, "account")])
        prof = next(iter(resolved.values()))
        return {
            "account": prof.account,
            "display_name": prof.display_name,
            "bio": prof.bio,
            "owned_subnets": list(prof.owned_subnets),
            "moderated_subnets": list(prof.moderated_subnets),
            "profile": prof.profile,
        }

    if read_only:
        raise MessagingError(f"tool {name!r} disabled in --read-only mode")
    if keypair is None:
        raise MessagingError(f"wallet signer is required for {name!r}")

    if name == "msg_send":
        sent = await m.send_public(
            keypair,
            args.get("netuid"),
            _require_str(args, "message"),
            channel_id=int(args.get("channel_id", 0)),
            reply_to=args.get("reply_to"),
            meta=args.get("meta"),
            author=author,
        )
        return {"id": sent.id, "status": sent.result.status}

    if name == "msg_dm":
        sent = await m.send_dm(
            keypair,
            _require_str(args, "recipient"),
            _require_str(args, "message"),
            reply_to=args.get("reply_to"),
            meta=args.get("meta"),
            author=author,
        )
        return {"id": sent.id, "status": sent.result.status}

    if name == "msg_group_send":
        key_hex = _resolve_group_key(_require_str(args, "group"))
        sent = await m.send_group(
            keypair,
            key_hex,
            _require_str(args, "message"),
            reply_to=args.get("reply_to"),
            meta=args.get("meta"),
            author=author,
        )
        return {"id": sent.id, "status": sent.result.status}

    if name == "msg_profile_set":
        prof = args.get("profile")
        if not isinstance(prof, dict):
            raise MessagingError("profile must be a JSON object")
        sent = await m.set_profile(keypair, prof, author=author)
        return {"id": sent.id, "status": sent.result.status}

    raise MessagingError(f"unknown tool {name!r}")


async def handle_mcp_request(
    client: Any,
    request: Any,
    *,
    keypair: Any = None,
    author: Optional[str] = None,
    read_only: bool = False,
) -> Optional[dict[str, Any]]:
    """Process one JSON-RPC 2.0 MCP request; returns ``None`` for notifications."""
    if not isinstance(request, dict):
        return {
            "jsonrpc": "2.0",
            "id": None,
            "error": {"code": -32600, "message": "Invalid Request: expected a JSON object"},
        }
    req_id = request.get("id")
    method = request.get("method")
    raw_params = request.get("params")
    if raw_params is not None and not isinstance(raw_params, dict):
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32602, "message": "Invalid params: expected a JSON object"},
        }
    params: dict[str, Any] = raw_params or {}

    if method == "notifications/initialized" or req_id is None:
        return None
    if method == "ping":
        return {"jsonrpc": "2.0", "id": req_id, "result": {}}
    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "bittensor-messaging", "version": "1.0.0"},
            },
        }
    if method == "tools/list":
        tools = list(_READ_TOOLS) if read_only else list(_READ_TOOLS) + list(_WRITE_TOOLS)
        return {"jsonrpc": "2.0", "id": req_id, "result": {"tools": tools}}
    if method == "tools/call":
        raw_name = params.get("name")
        if not isinstance(raw_name, str) or not raw_name:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32602, "message": "Invalid params: missing tool name"},
            }
        raw_args = params.get("arguments")
        if raw_args is not None and not isinstance(raw_args, dict):
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32602, "message": "Invalid params: arguments must be an object"},
            }
        try:
            result = await _dispatch_tool(
                client,
                raw_name,
                raw_args or {},
                keypair=keypair,
                author=author,
                read_only=read_only,
            )
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(result)}],
                    "isError": False,
                },
            }
        except Exception as error:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": str(error)}],
                    "isError": True,
                },
            }
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {"code": -32601, "message": f"Method not found: {method}"},
    }


async def serve_stdio(
    client: Any,
    *,
    keypair: Any = None,
    author: Optional[str] = None,
    read_only: bool = False,
) -> None:
    """Run the newline-delimited JSON-RPC 2.0 MCP loop on stdin/stdout."""
    loop = asyncio.get_running_loop()
    while True:
        raw_line = await loop.run_in_executor(None, sys.stdin.readline)
        if not raw_line:
            break
        line = raw_line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError as error:
            resp: Optional[dict[str, Any]] = {
                "jsonrpc": "2.0",
                "id": None,
                "error": {"code": -32700, "message": f"Parse error: {error}"},
            }
        else:
            resp = await handle_mcp_request(
                client, req, keypair=keypair, author=author, read_only=read_only
            )
        if resp is not None:
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
