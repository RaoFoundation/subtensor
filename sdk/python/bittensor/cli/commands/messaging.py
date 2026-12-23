"""`btcli msg`: off-chain account messaging — DMs, private groups, public spaces, and moderation."""

from __future__ import annotations

import contextlib
import json
import sys
from datetime import datetime, timezone
from typing import Annotated, Any, Callable, Optional

import typer

from ... import config as cfg
from ... import wallets
from ...intents import AddProxy, RemoveProxy, SetMessagingSpace
from ...messaging import VerifiedMessage
from ...settings import DOCS_URL
from ..context import AppContext, ctx_of
from ..globals import with_globals, with_tx_globals, with_unlock_globals
from ..helpers import list_coldkeys
from ..prompt import confirm_wallet

app = typer.Typer(
    no_args_is_help=True,
    help=(
        "Send encrypted DMs, private group messages, and public space posts.\n\n"
        f"Docs: {DOCS_URL}/messaging/protocol"
    ),
)
group_app = typer.Typer(
    no_args_is_help=True,
    help="Symmetric-key encrypted private groups over Scope::Private.",
)
app.add_typer(group_app, name="group")

NetuidOpt = Annotated[
    Optional[int],
    typer.Option("--netuid", "-s", help="Subnet netuid (omit for the general space)."),
]
AuthorOpt = Annotated[
    Optional[str],
    typer.Option("--author", help="Account to act as when signing with a Messaging proxy."),
]
HotkeyOpt = Annotated[
    bool,
    typer.Option("--use-hotkey", help="Use the wallet hotkey instead of coldkey."),
]
LimitOpt = Annotated[int, typer.Option("--limit", "-l", help="Maximum messages to load.")]
SinceOpt = Annotated[
    Optional[int],
    typer.Option("--since", help="Only include messages at or after this Unix ms timestamp."),
]
FollowOpt = Annotated[
    bool,
    typer.Option("--follow", "-f", help="Stream live messages until interrupted."),
]
ReplyToOpt = Annotated[
    Optional[str],
    typer.Option("--reply-to", help="Optional 0x statement ID to reply to."),
]


def _register_book_names(app_ctx: AppContext) -> None:
    for name, ss58 in list_coldkeys(app_ctx.wallet_path):
        app_ctx.output.name_address(ss58, name)
        app_ctx.output.classify_address(ss58, "coldkey")
    for entry in cfg.load_addresses() + cfg.load_proxies():
        app_ctx.output.name_address(entry.get("address"), entry.get("name"))


def _read_body(message: str) -> str:
    return sys.stdin.read() if message == "-" else message


def _unlock_signer(app_ctx: AppContext, *, use_hotkey: bool):
    confirm_wallet(
        app_ctx,
        help_text="Wallet used for messaging.",
        require_coldkey=not use_hotkey,
        allow_multisig=False,
    )
    wallet = app_ctx.wallet()
    if use_hotkey:
        try:
            return wallets.signing_keypair(wallet, "hotkey")
        except Exception as error:
            app_ctx.output.error(str(error))
            raise typer.Exit(1)
    return app_ctx._unlock_coldkey(wallet)


def _opt_account(app_ctx: AppContext, flag: str, value: Optional[str]) -> Optional[str]:
    return None if value is None else app_ctx.resolve_account(flag, value)


def _format_time(time_ms: int) -> str:
    return datetime.fromtimestamp(time_ms / 1000.0, tz=timezone.utc).strftime("%Y-%m-%d %H:%M")


def _format_bytes(n: int) -> str:
    for unit, div in (("GiB", 1024**3), ("MiB", 1024**2)):
        if n >= div:
            return f"{n / div:.2f} {unit}"
    return f"{n / 1024:.1f} KiB" if n >= 1024 else f"{n} B"


def _message_text(msg: VerifiedMessage) -> str:
    body = (
        msg.text if msg.text is not None else f"<binary {len(msg.data)} B: 0x{msg.data.hex()[:32]}>"
    )
    return f"↳ {msg.reply_to[:10]}…\n{body}" if msg.reply_to else body


def _message_record(msg: VerifiedMessage) -> dict[str, Any]:
    rec: dict[str, Any] = {
        "id": msg.id,
        "author": msg.author,
        "signer": msg.signer,
        "time_ms": msg.time_ms,
        "text": msg.text,
    }
    if msg.text is None:
        rec["data_hex"] = "0x" + msg.data.hex()
    if msg.space_id is not None:
        rec["space_id"] = msg.space_id
    if msg.channel_id is not None:
        rec["channel_id"] = msg.channel_id
    if msg.reply_to is not None:
        rec["reply_to"] = msg.reply_to
    if msg.kind is not None:
        rec["kind"] = msg.kind
    if msg.meta is not None:
        rec["meta"] = msg.meta
    return rec


def _emit_live(app_ctx: AppContext, msg: VerifiedMessage, *, show_channel: bool = False) -> None:
    app_ctx.output.message_item(
        msg.author,
        _format_time(msg.time_ms),
        _message_text(msg),
        channel=msg.channel_id if show_channel else None,
        record=_message_record(msg),
    )


def _show_feed(
    app_ctx: AppContext,
    title: str,
    *,
    follow: bool,
    show_channel: bool = False,
    read_fn: Callable[[Any], Any],
    sub_fn: Callable[[Any], Any],
) -> None:
    if follow:

        async def _stream(client: Any) -> None:
            async for event in sub_fn(client):
                if event.kind == "page" and event.page is not None:
                    for msg in reversed(event.page.messages):
                        _emit_live(app_ctx, msg, show_channel=show_channel)
                elif event.kind == "message" and event.message is not None:
                    _emit_live(app_ctx, event.message, show_channel=show_channel)

        with contextlib.suppress(KeyboardInterrupt):
            app_ctx.run(_stream)
        return

    page = app_ctx.run(read_fn)
    items = [
        (
            m.author,
            _format_time(m.time_ms),
            _message_text(m),
            m.channel_id if show_channel else None,
            _message_record(m),
        )
        for m in reversed(page.messages)
    ]
    app_ctx.output.message_feed(title, items)


def _space_label(netuid: Optional[int], channel: Optional[int] = None) -> str:
    base = "general" if netuid is None else f"subnet {netuid}"
    return base if channel is None else f"{base} #{channel}"


@app.command("dm")
@with_unlock_globals
def dm_send(
    ctx: typer.Context,
    recipient: str = typer.Argument(
        ...,
        help="Recipient SS58, wallet name, address-book name, proxy-book name, or multisig name.",
    ),
    message: str = typer.Argument(..., help="Message text, or '-' to read from stdin."),
    reply_to: ReplyToOpt = None,
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Send an end-to-end encrypted direct message."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    recipient_addr = app_ctx.resolve_account("recipient", recipient)
    assert recipient_addr is not None
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    body = _read_body(message)
    sent = app_ctx.run(
        lambda c: c.messaging.send_dm(
            kp, recipient_addr, body, reply_to=reply_to, author=author_addr
        )
    )
    app_ctx.output.detail(
        "dm sent",
        {"recipient": app_ctx.output.account_text(recipient_addr, kind="coldkey"), "id": sent.id},
        json_fields={"id": sent.id, "recipient": recipient_addr, "status": sent.result.status},
    )


@app.command("inbox")
@with_unlock_globals
def dm_inbox(
    ctx: typer.Context,
    peer: Optional[str] = typer.Argument(
        None,
        help="Optional peer address or name to view a two-way conversation instead of all DMs.",
    ),
    limit: LimitOpt = 50,
    since: SinceOpt = None,
    follow: FollowOpt = False,
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Read your encrypted DM inbox or a two-way conversation with one peer."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    peer_addr = _opt_account(app_ctx, "peer", peer)
    author_addr = _opt_account(app_ctx, "author", author)
    if author_addr is not None and peer_addr is None:
        app_ctx.output.error(
            "--author requires a PEER argument (incoming inbox is keyed by signer)"
        )
        raise typer.Exit(2)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    _show_feed(
        app_ctx,
        f"dm with {peer}" if peer is not None else "dm inbox",
        follow=follow,
        read_fn=lambda c: (
            c.messaging.read_dm(kp, peer_addr, author=author_addr, since=since, limit=limit)
            if peer_addr is not None
            else c.messaging.read_inbox(kp, since=since, limit=limit)
        ),
        sub_fn=lambda c: (
            c.messaging.subscribe_dm(kp, peer_addr, author=author_addr, since=since, limit=limit)
            if peer_addr is not None
            else c.messaging.subscribe_inbox(kp, since=since, limit=limit)
        ),
    )


@app.command("send")
@with_unlock_globals
def public_send(
    ctx: typer.Context,
    message: str = typer.Argument(..., help="Message text, or '-' to read from stdin."),
    netuid: NetuidOpt = None,
    channel: int = typer.Option(0, "--channel", "-c", help="Channel ID within the space."),
    reply_to: ReplyToOpt = None,
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Post a message to a public space channel."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    body = _read_body(message)
    sent = app_ctx.run(
        lambda c: c.messaging.send_public(
            kp, netuid, body, channel_id=channel, reply_to=reply_to, author=author_addr
        )
    )
    app_ctx.output.detail(
        "message sent",
        {"space": _space_label(netuid, channel), "id": sent.id},
        json_fields={
            "id": sent.id,
            "space": _space_label(netuid, channel),
            "status": sent.result.status,
        },
    )


@app.command("read")
@with_globals
def public_read(
    ctx: typer.Context,
    netuid: NetuidOpt = None,
    channel: Optional[int] = typer.Option(
        None, "--channel", "-c", help="Channel ID (default 0 unless --all-channels)."
    ),
    all_channels: bool = typer.Option(
        False, "--all-channels", help="Read every channel in the space."
    ),
    author_filter: Optional[str] = typer.Option(
        None,
        "--from",
        "--by",
        help="Filter by author (without --netuid, queries across all spaces).",
    ),
    limit: LimitOpt = 50,
    since: SinceOpt = None,
    follow: FollowOpt = False,
):
    """Read or follow public channel messages, or an author's public posts across all spaces."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    from_addr = _opt_account(app_ctx, "from", author_filter)
    by_author_global = (
        from_addr is not None and netuid is None and channel is None and not all_channels
    )
    channel_id = None if all_channels else (0 if channel is None else channel)
    title = f"posts by {author_filter}" if by_author_global else _space_label(netuid, channel_id)
    _show_feed(
        app_ctx,
        title,
        follow=follow,
        show_channel=all_channels or by_author_global,
        read_fn=lambda c: (
            c.messaging.read_by_author([from_addr], since=since, limit=limit)
            if by_author_global and from_addr is not None
            else c.messaging.read_public(
                netuid,
                channel_id=channel_id,
                authors=[from_addr] if from_addr is not None else None,
                since=since,
                limit=limit,
            )
        ),
        sub_fn=lambda c: (
            c.messaging.subscribe_by_author([from_addr], since=since, limit=limit)
            if by_author_global and from_addr is not None
            else c.messaging.subscribe_public(
                netuid,
                channel_id=channel_id,
                authors=[from_addr] if from_addr is not None else None,
                since=since,
                limit=limit,
            )
        ),
    )


@app.command("spaces")
@with_globals
def list_spaces(ctx: typer.Context):
    """List all live public messaging spaces, channels, and posting rules."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    spaces = app_ctx.run(lambda c: c.messaging.spaces())
    rows, records = [], []
    for sp in spaces:
        ch_summary = ", ".join(f"#{ch.id} {ch.name} ({ch.post})" for ch in sp.channels)
        rows.append(
            [
                "general"
                if sp.netuid is None
                else app_ctx.output.subnet_text(sp.netuid, symbol=False),
                app_ctx.output.account_text(sp.owner, kind="coldkey") if sp.owner else "—",
                str(len(sp.moderators)),
                ch_summary,
            ]
        )
        records.append(
            {
                "netuid": sp.netuid,
                "id": sp.id,
                "owner": sp.owner,
                "channels": [{"id": ch.id, "name": ch.name, "post": ch.post} for ch in sp.channels],
                "moderators": list(sp.moderators),
            }
        )
    app_ctx.output.columns(
        "messaging spaces",
        ["space", "owner", "mods", "channels"],
        rows,
        records=records,
        right_align={2},
    )


@app.command("status")
@with_globals
def show_status(
    ctx: typer.Context,
    account: Optional[str] = typer.Argument(
        None, help="Account to inspect quota for (defaults to configured wallet)."
    ),
    use_hotkey: HotkeyOpt = False,
):
    """Show messaging retention and your account's byte quota."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    addr = _opt_account(app_ctx, "account", account)
    if addr is None:
        try:
            w = app_ctx.wallet()
            addr = (w.hotkeypub if use_hotkey else w.coldkeypub).ss58_address
        except Exception:
            addr = None

    st = app_ctx.run(lambda c: c.messaging.status(addr))
    fields: dict[str, Any] = {}
    if st.account is not None and addr is not None:
        fields["account"] = app_ctx.output.account_text(addr, kind="coldkey")
        if st.account.budget_bytes == 0:
            fields["quota"] = "0 B (stake >= 0.1 TAO or register as a neuron to post)"
        else:
            used = _format_bytes(st.account.used_bytes)
            budget = _format_bytes(st.account.budget_bytes)
            rem = _format_bytes(st.account.remaining_bytes)
            fields["quota"] = f"{used} / {budget} ({rem} remaining)"
    fields["retention"] = (
        "permanent (archive)" if st.archive else f"{st.retention_ms // 86_400_000} days"
    )
    if not st.caught_up:
        fields["sync"] = "catching up"
    if app_ctx.output.verbosity > 0 or st.account is None:
        fields["node_storage"] = (
            f"{_format_bytes(st.global_bytes)} / {_format_bytes(st.max_store_bytes)}"
        )
    json_fields: dict[str, Any] = {
        "archive": st.archive,
        "retention_ms": st.retention_ms,
        "max_store_bytes": st.max_store_bytes,
        "global_bytes": st.global_bytes,
        "disk_horizon_ms": st.disk_horizon_ms,
        "caught_up": st.caught_up,
    }
    if st.account is not None and addr is not None:
        json_fields["account"] = {
            "address": addr,
            "used_bytes": st.account.used_bytes,
            "budget_bytes": st.account.budget_bytes,
            "remaining_bytes": st.account.remaining_bytes,
            "token_bucket_bytes": st.account.token_bucket_bytes,
        }
    app_ctx.output.detail("messaging status", fields, json_fields=json_fields)


@app.command("remove")
@with_unlock_globals
def mod_remove(
    ctx: typer.Context,
    message_id: str = typer.Argument(..., help="0x-prefixed 32-byte statement hash to remove."),
    netuid: NetuidOpt = None,
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Remove a public message as a space moderator."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    sent = app_ctx.run(
        lambda c: c.messaging.remove_message(kp, netuid, message_id, author=author_addr)
    )
    app_ctx.output.detail(
        "message removed",
        {"space": _space_label(netuid), "target": message_id},
        json_fields={
            "id": sent.id,
            "target": message_id,
            "space": _space_label(netuid),
            "status": sent.result.status,
        },
    )


@app.command("ban")
@with_unlock_globals
def mod_ban(
    ctx: typer.Context,
    account: str = typer.Argument(
        ..., help="Account to ban or unban (SS58, wallet, or address-book name)."
    ),
    netuid: NetuidOpt = None,
    unban: bool = typer.Option(False, "--unban", help="Lift an existing ban."),
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Ban or unban an account in a public space."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    target_addr = app_ctx.resolve_account("account", account)
    assert target_addr is not None
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    sent = app_ctx.run(
        lambda c: c.messaging.ban(kp, netuid, target_addr, active=not unban, author=author_addr)
    )
    app_ctx.output.detail(
        "account unbanned" if unban else "account banned",
        {
            "account": app_ctx.output.account_text(target_addr, kind="coldkey"),
            "space": _space_label(netuid),
        },
        json_fields={
            "id": sent.id,
            "account": target_addr,
            "space": _space_label(netuid),
            "active": not unban,
            "status": sent.result.status,
        },
    )


@app.command("bans")
@with_globals
def mod_bans(ctx: typer.Context, netuid: NetuidOpt = None):
    """List active banned accounts in a public space."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    bans = app_ctx.run(lambda c: c.messaging.active_bans(netuid))
    app_ctx.output.columns(
        f"active bans ({_space_label(netuid)})",
        ["account"],
        [[app_ctx.output.account_text(addr, kind="coldkey")] for addr in bans],
        records=[{"account": addr} for addr in bans],
    )


@app.command("delegate")
@with_tx_globals
def delegate_proxy(
    ctx: typer.Context,
    delegate: str = typer.Argument(
        ..., help="Delegate key (SS58, wallet, or address-book name) to authorize or revoke."
    ),
    remove: bool = typer.Option(False, "--remove", help="Revoke an existing Messaging proxy."),
):
    """Grant or revoke a zero-delay ProxyType::Messaging delegate for this account."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    delegate_addr = app_ctx.resolve_account("delegate", delegate)
    assert delegate_addr is not None
    intent = (
        RemoveProxy(delegate_ss58=delegate_addr, proxy_type="Messaging", delay=0)
        if remove
        else AddProxy(delegate_ss58=delegate_addr, proxy_type="Messaging", delay=0)
    )
    app_ctx.submit(intent)


@app.command("configure")
@with_tx_globals
def configure_space(
    ctx: typer.Context,
    channels: str = typer.Option(
        ...,
        "--channels",
        help='JSON list of channels: \'[{"id":0,"name":"general","post":"Staked"}]\'.',
    ),
    netuid: NetuidOpt = None,
    moderators: Optional[str] = typer.Option(
        None, "--moderators", help="Comma-separated extra moderator addresses/names."
    ),
):
    """Configure channels and moderators for a public messaging space."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    try:
        parsed_channels = json.loads(channels)
    except json.JSONDecodeError as error:
        raise ValueError(f"--channels must be a JSON list: {error}") from None
    if not isinstance(parsed_channels, list) or not all(
        isinstance(c, dict) for c in parsed_channels
    ):
        raise ValueError("--channels must be a JSON list of channel objects")
    mods: list[str] = []
    if moderators:
        for part in (p.strip() for p in moderators.split(",") if p.strip()):
            addr = app_ctx.resolve_account("moderators", part)
            if addr is not None:
                mods.append(addr)
    app_ctx.submit(SetMessagingSpace(netuid=netuid, channels=parsed_channels, moderators=mods))


# --- Private group subcommands (`btcli msg group ...`) ------------------------


def _normalize_group_key(value: str) -> Optional[str]:
    s = value.strip()
    raw = s[2:] if s.startswith(("0x", "0X")) else s
    if len(raw) != 64:
        return None
    try:
        bytes.fromhex(raw)
    except ValueError:
        return None
    return "0x" + raw.lower()


def _resolve_group(app_ctx: AppContext, group: str) -> tuple[str, Optional[str]]:
    """Resolve a saved group name or raw 32-byte hex key to ``(key_hex, saved_name)``."""
    entry = cfg.get_group(group)
    if entry and isinstance(entry.get("key"), str):
        return entry["key"], str(entry["name"])
    raw_key = _normalize_group_key(group)
    if raw_key is not None:
        return raw_key, None
    app_ctx.output.error(f"unknown group {group!r} (run 'btcli msg group list' or pass a 0x key)")
    raise typer.Exit(2)


@group_app.command("create")
@with_globals
def group_create(
    ctx: typer.Context,
    name: str = typer.Argument(..., help="Local name for the new private group."),
    force: bool = typer.Option(False, "--force", help="Overwrite an existing saved group name."),
):
    """Create a private group and save its key in the local group book."""
    app_ctx: AppContext = ctx_of(ctx)
    if not force and cfg.get_group(name) is not None:
        app_ctx.output.error(f"group {name!r} already exists (pass --force to replace)")
        raise typer.Exit(2)
    info = app_ctx.run(lambda c: c.messaging.create_group())
    cfg.add_group(name, info.group_key, topic=info.topic)
    app_ctx.output.detail(
        "private group created",
        {"name": name, "topic": info.topic},
        json_fields={"name": name, "group_key": info.group_key, "topic": info.topic},
    )


@group_app.command("list")
@with_globals
def group_list(
    ctx: typer.Context,
    show_keys: bool = typer.Option(False, "--show-keys", help="Display raw symmetric group keys."),
):
    """List saved private groups."""
    app_ctx: AppContext = ctx_of(ctx)
    entries = cfg.load_groups()
    records = [
        {
            "name": e.get("name"),
            "topic": e.get("topic"),
            **({"key": e.get("key")} if show_keys else {}),
        }
        for e in entries
    ]
    if not entries and not app_ctx.output.json_mode:
        app_ctx.output.message("No saved private groups.")
        return
    headers = ["name", "topic", "key"] if show_keys else ["name", "topic"]
    rows = [
        [str(e.get("name", "")), str(e.get("topic") or "—")]
        + ([str(e.get("key", ""))] if show_keys else [])
        for e in entries
    ]
    app_ctx.output.columns("private groups", headers, rows, records=records)


@group_app.command("join")
@with_unlock_globals
def group_join(
    ctx: typer.Context,
    name: Optional[str] = typer.Argument(
        None,
        help="Local group name (required with --key; optional override when importing from inbox).",
    ),
    key: Optional[str] = typer.Option(
        None,
        "--key",
        "-k",
        help="Raw 0x-prefixed 32-byte group key (omit to import invites from your DM inbox).",
    ),
    from_account: Optional[str] = typer.Option(
        None,
        "--from",
        help="Only import inbox invites sent by this account (SS58, wallet, or address-book name).",
    ),
    limit: LimitOpt = 50,
    force: bool = typer.Option(False, "--force", help="Overwrite an existing saved group name."),
    use_hotkey: HotkeyOpt = False,
):
    """Join a private group from your encrypted DM inbox or a shared --key."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    if key is not None:
        if not name:
            app_ctx.output.error("NAME is required when passing --key")
            raise typer.Exit(2)
        norm = _normalize_group_key(key)
        if norm is None:
            app_ctx.output.error("--key must be a 32-byte hex string")
            raise typer.Exit(2)
        if not force and cfg.get_group(name) is not None:
            app_ctx.output.error(f"group {name!r} already exists (pass --force to replace)")
            raise typer.Exit(2)
        cfg.add_group(name, norm)
        app_ctx.output.detail("joined private group", {"name": name})
        return

    from_addr = _opt_account(app_ctx, "from", from_account)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    page = app_ctx.run(
        lambda c: (
            c.messaging.read_dm(kp, from_addr, limit=limit)
            if from_addr is not None
            else c.messaging.read_inbox(kp, limit=limit)
        )
    )
    joined: list[dict[str, Any]] = []
    skipped: list[str] = []
    seen_keys: set[str] = set()
    for msg in page.messages:
        if not msg.text:
            continue
        try:
            payload = json.loads(msg.text)
        except ValueError:
            continue
        if not isinstance(payload, dict) or payload.get("type") != "group_invite":
            continue
        inv_key = _normalize_group_key(str(payload.get("groupKey") or payload.get("key") or ""))
        if inv_key is None or inv_key in seen_keys:
            continue
        seen_keys.add(inv_key)
        local_name = name or str(payload.get("name") or "").strip() or f"group-{inv_key[2:10]}"
        if not force and cfg.get_group(local_name) is not None:
            skipped.append(local_name)
            continue
        cfg.add_group(local_name, inv_key)
        joined.append({"name": local_name, "from": msg.author})
        if name:
            break

    if app_ctx.output.json_mode:
        app_ctx.output._json({"joined": joined, "skipped": skipped})
        return
    if not joined:
        note = f" (skipped existing: {', '.join(skipped)})" if skipped else ""
        app_ctx.output.message(f"No new group invites found{note}.")
        return
    rows = [[j["name"], app_ctx.output.account_text(j["from"], kind="coldkey")] for j in joined]
    app_ctx.output.columns("joined private groups", ["group", "invited by"], rows)


@group_app.command("invite")
@with_unlock_globals
def group_invite(
    ctx: typer.Context,
    group: str = typer.Argument(..., help="Saved group name or 0x-prefixed 32-byte key."),
    recipient: str = typer.Argument(..., help="Member SS58, wallet, or address-book name."),
    name: Optional[str] = typer.Option(None, "--name", help="Group name sent in the invite DM."),
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Send a private group key to a member via an encrypted DM."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    key_hex, saved_name = _resolve_group(app_ctx, group)
    recipient_addr = app_ctx.resolve_account("recipient", recipient)
    assert recipient_addr is not None
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    invite_name = name if name is not None else saved_name
    sent = app_ctx.run(
        lambda c: c.messaging.invite_group(
            kp, recipient_addr, key_hex, name=invite_name, author=author_addr
        )
    )
    app_ctx.output.detail(
        "group invite sent",
        {
            "group": invite_name or f"{key_hex[:10]}…",
            "recipient": app_ctx.output.account_text(recipient_addr, kind="coldkey"),
            "id": sent.id,
        },
        json_fields={
            "group": invite_name,
            "recipient": recipient_addr,
            "id": sent.id,
            "status": sent.result.status,
        },
    )


@group_app.command("send")
@with_unlock_globals
def group_send(
    ctx: typer.Context,
    group: str = typer.Argument(..., help="Saved group name or 0x-prefixed 32-byte key."),
    message: str = typer.Argument(..., help="Message text, or '-' to read from stdin."),
    reply_to: ReplyToOpt = None,
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Post an encrypted message to a private group."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    key_hex, saved_name = _resolve_group(app_ctx, group)
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    body = _read_body(message)
    sent = app_ctx.run(
        lambda c: c.messaging.send_group(kp, key_hex, body, reply_to=reply_to, author=author_addr)
    )
    app_ctx.output.detail(
        "group message sent",
        {"group": saved_name or f"{key_hex[:10]}…", "id": sent.id},
        json_fields={"group": saved_name, "id": sent.id, "status": sent.result.status},
    )


@group_app.command("read")
@with_globals
def group_read(
    ctx: typer.Context,
    group: str = typer.Argument(..., help="Saved group name or 0x-prefixed 32-byte key."),
    limit: LimitOpt = 50,
    since: SinceOpt = None,
    follow: FollowOpt = False,
):
    """Read or follow encrypted messages in a private group."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    key_hex, saved_name = _resolve_group(app_ctx, group)
    _show_feed(
        app_ctx,
        f"private group {saved_name or f'{key_hex[:10]}…'}",
        follow=follow,
        read_fn=lambda c: c.messaging.read_group(key_hex, since=since, limit=limit),
        sub_fn=lambda c: c.messaging.subscribe_group(key_hex, since=since, limit=limit),
    )


@group_app.command("remove")
@with_globals
def group_remove(
    ctx: typer.Context,
    name: str = typer.Argument(..., help="Saved group name to remove from local config."),
):
    """Remove a private group from the local group book."""
    app_ctx: AppContext = ctx_of(ctx)
    if not cfg.remove_group(name):
        app_ctx.output.error(f"group {name!r} not found")
        raise typer.Exit(2)
    app_ctx.output.detail("group removed", {"name": name})


@group_app.command("sync")
@with_unlock_globals
def group_sync(
    ctx: typer.Context,
    push: bool = typer.Option(
        True, "--push/--no-push", help="Upload merged groups to your encrypted self-sync slot."
    ),
    force: bool = typer.Option(
        False, "--force", help="Overwrite conflicting remote group keys with local entries."
    ),
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Sync local private groups with your encrypted on-network backup slot."""
    app_ctx: AppContext = ctx_of(ctx)
    author_addr = _opt_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    local = {
        str(e["name"]): str(e["key"])
        for e in cfg.load_groups()
        if isinstance(e.get("name"), str) and isinstance(e.get("key"), str)
    }

    async def _sync(client: Any) -> tuple[dict[str, str], dict[str, str], bool]:
        remote_rec = await client.messaging.read_self_record(kp, "groups", author=author_addr)
        remote = await client.messaging.load_groups(kp, author=author_addr)
        conflicts = sorted(n for n in local if n in remote and local[n] != remote[n])
        if conflicts and not force:
            raise ValueError(
                f"conflicting remote group key(s) for {', '.join(conflicts)}; "
                "rename locally or pass --force"
            )
        merged = {**remote, **local}
        stale = (
            remote_rec is not None
            and (datetime.now(tz=timezone.utc).timestamp() * 1000 - remote_rec.time_ms)
            > 15 * 86_400_000
        )
        should_push = push and bool(merged) and (merged != remote or stale)
        if should_push:
            await client.messaging.save_groups(kp, merged, author=author_addr)
        return remote, merged, should_push

    remote, merged, pushed = app_ctx.run(_sync)
    pulled = [name for name in remote if name not in local]
    for name in pulled:
        cfg.add_group(name, remote[name])
    app_ctx.output.detail(
        "private groups synced",
        {
            "total": len(merged),
            "pulled": ", ".join(pulled) if pulled else "none",
            "pushed": "yes" if pushed else "no",
        },
        json_fields={
            "total": len(merged),
            "pulled": pulled,
            "pushed": pushed,
            "groups": sorted(merged),
        },
    )


@app.command("conversations")
@with_unlock_globals
def dm_conversations(
    ctx: typer.Context,
    limit: LimitOpt = 200,
    use_hotkey: HotkeyOpt = False,
):
    """List recent encrypted DM conversations grouped by peer."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    convs = app_ctx.run(lambda c: c.messaging.list_conversations(kp, limit=limit))
    records = [
        {
            "peer": c.peer,
            "message_count": c.message_count,
            "last_message": _message_record(c.last_message),
        }
        for c in convs
    ]
    if not convs and not app_ctx.output.json_mode:
        app_ctx.output.message("No DM conversations found.")
        return
    rows = [
        [
            app_ctx.output.account_text(c.peer, kind="coldkey"),
            _format_time(c.last_message.time_ms),
            str(c.message_count),
            (_message_text(c.last_message).splitlines() or [""])[0][:60],
        ]
        for c in convs
    ]
    app_ctx.output.columns(
        "dm conversations", ["peer", "last", "msgs", "preview"], rows, records=records
    )


@app.command("profile")
@with_unlock_globals
def account_profile(
    ctx: typer.Context,
    account: Optional[str] = typer.Argument(
        None, help="Account to inspect (omit to inspect or update your wallet's profile)."
    ),
    name: Optional[str] = typer.Option(None, "--name", help="Set display name."),
    bio: Optional[str] = typer.Option(None, "--bio", help="Set short bio or agent description."),
    url: Optional[str] = typer.Option(None, "--url", help="Set website or endpoint URL."),
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Read or update an account's replaceable messaging profile / agent card."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    updating = any(v is not None for v in (name, bio, url))
    if updating and account is not None:
        app_ctx.output.error(
            "cannot combine ACCOUNT with --name/--bio/--url (use --author for proxy updates)"
        )
        raise typer.Exit(2)
    if updating:
        author_addr = _opt_account(app_ctx, "author", author)
        kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
        target = author_addr or kp.ss58_address

        async def _update(client: Any) -> tuple[dict[str, Any], str]:
            cur = dict(await client.messaging.get_profile(target) or {})
            if name is not None:
                cur["name"] = name
            if bio is not None:
                cur["bio"] = bio
            if url is not None:
                cur["url"] = url
            sent = await client.messaging.set_profile(kp, cur, author=author_addr)
            return cur, sent.id

        prof, stmt_id = app_ctx.run(_update)
        app_ctx.output.detail(
            "profile updated",
            {"account": app_ctx.output.account_text(target, kind="coldkey"), **prof, "id": stmt_id},
            json_fields={"account": target, "profile": prof, "id": stmt_id},
        )
        return

    target_addr = _opt_account(app_ctx, "account", account)
    if target_addr is None:
        target_addr = app_ctx.wallet().coldkeypub.ss58_address
    resolved = app_ctx.run(lambda c: c.messaging.resolve_authors([target_addr]))
    prof_info = resolved[target_addr]
    fields: dict[str, Any] = {
        "account": app_ctx.output.account_text(prof_info.account, kind="coldkey"),
        "name": prof_info.display_name or "—",
        "bio": prof_info.bio or "—",
    }
    if prof_info.owned_subnets:
        fields["owns"] = ", ".join(f"SN{n}" for n in prof_info.owned_subnets)
    if prof_info.profile and prof_info.profile.get("url"):
        fields["url"] = str(prof_info.profile["url"])
    app_ctx.output.detail(
        "account profile",
        fields,
        json_fields={
            "account": prof_info.account,
            "display_name": prof_info.display_name,
            "bio": prof_info.bio,
            "owned_subnets": list(prof_info.owned_subnets),
            "moderated_subnets": list(prof_info.moderated_subnets),
            "profile": prof_info.profile,
        },
    )


@app.command("mcp")
@with_unlock_globals
def msg_mcp(
    ctx: typer.Context,
    read_only: bool = typer.Option(
        False, "--read-only", help="Expose only read tools (disable sending and profile updates)."
    ),
    author: AuthorOpt = None,
    use_hotkey: HotkeyOpt = False,
):
    """Run a stdio MCP server exposing Bittensor messaging tools to AI agents."""
    from ..mcp_messaging import serve_stdio

    app_ctx: AppContext = ctx_of(ctx)
    author_addr = _opt_account(app_ctx, "author", author)
    kp = None
    if not read_only or app_ctx.wallet_name is not None:
        kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    app_ctx.run(lambda c: serve_stdio(c, keypair=kp, author=author_addr, read_only=read_only))
