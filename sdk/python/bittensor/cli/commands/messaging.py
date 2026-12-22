"""`btcli msg`: off-chain account messaging — encrypted DMs, public spaces, and moderation."""

from __future__ import annotations

import contextlib
import json
import sys
from datetime import datetime, timezone
from typing import Any, Optional, Sequence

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
        "Send encrypted DMs, post in public spaces, and moderate channels.\n\n"
        f"Docs: {DOCS_URL}/messaging/protocol"
    ),
)


def _register_book_names(app_ctx: AppContext) -> None:
    """Register local wallet, address-book, and proxy-book names with the renderer."""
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


def _resolve_optional_account(
    app_ctx: AppContext, flag: str, value: Optional[str]
) -> Optional[str]:
    if value is None:
        return None
    return app_ctx.resolve_account(flag, value)


def _format_time(time_ms: int) -> str:
    dt = datetime.fromtimestamp(time_ms / 1000.0, tz=timezone.utc)
    return dt.strftime("%Y-%m-%d %H:%M")


def _format_bytes(n: int) -> str:
    if n >= 1024 * 1024 * 1024:
        return f"{n / (1024 * 1024 * 1024):.2f} GiB"
    if n >= 1024 * 1024:
        return f"{n / (1024 * 1024):.2f} MiB"
    if n >= 1024:
        return f"{n / 1024:.1f} KiB"
    return f"{n} B"


def _message_text(msg: VerifiedMessage) -> str:
    text = msg.text
    return text if text is not None else f"<binary {len(msg.data)} B: 0x{msg.data.hex()[:32]}>"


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
    return rec


def _print_messages(
    app_ctx: AppContext,
    title: str,
    messages: Sequence[VerifiedMessage],
    *,
    show_channel: bool = False,
) -> None:
    ordered = list(reversed(messages))
    items = [
        (
            m.author,
            _format_time(m.time_ms),
            _message_text(m),
            m.channel_id if show_channel else None,
            _message_record(m),
        )
        for m in ordered
    ]
    app_ctx.output.message_feed(title, items)


def _emit_live_message(
    app_ctx: AppContext, msg: VerifiedMessage, *, show_channel: bool = False
) -> None:
    app_ctx.output.message_item(
        msg.author,
        _format_time(msg.time_ms),
        _message_text(msg),
        channel=msg.channel_id if show_channel else None,
        record=_message_record(msg),
    )


def _space_label(netuid: Optional[int], channel: Optional[int] = None) -> str:
    base = "general" if netuid is None else f"subnet {netuid}"
    return base if channel is None else f"{base} #{channel}"


def _parse_channels_arg(raw: str) -> list[dict[str, Any]]:
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError as error:
        raise ValueError(f"--channels must be a JSON list: {error}") from None
    if not isinstance(parsed, list) or not all(isinstance(ch, dict) for ch in parsed):
        raise ValueError("--channels must be a JSON list of channel objects")
    return parsed


def _parse_moderators_arg(app_ctx: AppContext, raw: Optional[str]) -> list[str]:
    if not raw:
        return []
    stripped = raw.strip()
    if stripped.startswith("["):
        try:
            items = json.loads(stripped)
        except json.JSONDecodeError as error:
            raise ValueError(f"--moderators JSON list is invalid: {error}") from None
        if not isinstance(items, list):
            raise ValueError("--moderators must be a JSON list or comma-separated addresses")
        values = [str(x).strip() for x in items if str(x).strip()]
    else:
        values = [part.strip() for part in stripped.split(",") if part.strip()]
    resolved: list[str] = []
    for item in values:
        addr = app_ctx.resolve_account("moderators", item)
        if addr is not None:
            resolved.append(addr)
    return resolved


@app.command("dm")
@with_unlock_globals
def dm_send(
    ctx: typer.Context,
    recipient: str = typer.Argument(
        ...,
        help="Recipient SS58, wallet name, address-book name, proxy-book name, or multisig name.",
    ),
    message: str = typer.Argument(..., help="Message text, or '-' to read from stdin."),
    author: Optional[str] = typer.Option(
        None, "--author", help="Account to post as when signing with a Messaging proxy."
    ),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Sign and encrypt with the wallet hotkey instead of coldkey."
    ),
):
    """Send an end-to-end encrypted direct message."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    recipient_addr = app_ctx.resolve_account("recipient", recipient)
    assert recipient_addr is not None
    author_addr = _resolve_optional_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    body = _read_body(message)
    sent = app_ctx.run(
        lambda client: client.messaging.send_dm(kp, recipient_addr, body, author=author_addr)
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
    limit: int = typer.Option(50, "--limit", "-l", help="Maximum messages to load."),
    since: Optional[int] = typer.Option(
        None, "--since", help="Only include messages at or after this Unix ms timestamp."
    ),
    follow: bool = typer.Option(
        False, "--follow", "-f", help="Stream live messages until interrupted."
    ),
    author: Optional[str] = typer.Option(
        None, "--author", help="Account whose DMs to read when acting through a Messaging proxy."
    ),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Decrypt with the wallet hotkey instead of coldkey."
    ),
):
    """Read your encrypted DM inbox or a two-way conversation with one peer."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    peer_addr = _resolve_optional_account(app_ctx, "peer", peer)
    author_addr = _resolve_optional_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)

    if follow:

        async def _stream(client):
            stream = (
                client.messaging.subscribe_dm(
                    kp, peer_addr, author=author_addr, since=since, limit=limit
                )
                if peer_addr is not None
                else client.messaging.subscribe_inbox(kp, since=since, limit=limit)
            )
            async for event in stream:
                if event.kind == "page" and event.page is not None:
                    for msg in reversed(event.page.messages):
                        _emit_live_message(app_ctx, msg)
                elif event.kind == "message" and event.message is not None:
                    _emit_live_message(app_ctx, event.message)

        with contextlib.suppress(KeyboardInterrupt):
            app_ctx.run(_stream)
        return

    page = app_ctx.run(
        lambda client: (
            client.messaging.read_dm(kp, peer_addr, author=author_addr, since=since, limit=limit)
            if peer_addr is not None
            else client.messaging.read_inbox(kp, since=since, limit=limit)
        )
    )
    title = f"dm with {peer}" if peer is not None else "dm inbox"
    _print_messages(app_ctx, title, page.messages)


@app.command("send")
@with_unlock_globals
def public_send(
    ctx: typer.Context,
    message: str = typer.Argument(..., help="Message text, or '-' to read from stdin."),
    netuid: Optional[int] = typer.Option(
        None, "--netuid", "-s", help="Subnet netuid (omit for the general space)."
    ),
    channel: int = typer.Option(0, "--channel", "-c", help="Channel ID within the space."),
    author: Optional[str] = typer.Option(
        None, "--author", help="Account to post as when signing with a Messaging proxy."
    ),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Sign with the wallet hotkey instead of coldkey."
    ),
):
    """Post a message to a public space channel."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    author_addr = _resolve_optional_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    body = _read_body(message)
    sent = app_ctx.run(
        lambda client: client.messaging.send_public(
            kp, netuid, body, channel_id=channel, author=author_addr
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
    netuid: Optional[int] = typer.Option(
        None,
        "--netuid",
        "-s",
        help="Subnet netuid (omit for general space, or all spaces with --from).",
    ),
    channel: Optional[int] = typer.Option(
        None,
        "--channel",
        "-c",
        help="Channel ID within the space (default 0 unless --all-channels).",
    ),
    all_channels: bool = typer.Option(
        False, "--all-channels", help="Read every channel in the space instead of only channel 0."
    ),
    author_filter: Optional[str] = typer.Option(
        None,
        "--from",
        "--by",
        help="Filter by author (SS58, wallet, or address-book name). "
        "Without --netuid, queries across all spaces.",
    ),
    limit: int = typer.Option(50, "--limit", "-l", help="Maximum messages to load."),
    since: Optional[int] = typer.Option(
        None, "--since", help="Only include messages at or after this Unix ms timestamp."
    ),
    follow: bool = typer.Option(
        False, "--follow", "-f", help="Stream live messages until interrupted."
    ),
):
    """Read or follow public channel messages, or an author's public posts across all spaces."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    from_addr = _resolve_optional_account(app_ctx, "from", author_filter)
    by_author_global = (
        from_addr is not None and netuid is None and channel is None and not all_channels
    )
    channel_id = None if all_channels else (0 if channel is None else channel)

    show_channel = all_channels or by_author_global

    if follow:

        async def _stream(client):
            stream = (
                client.messaging.subscribe_by_author([from_addr], since=since, limit=limit)
                if by_author_global and from_addr is not None
                else client.messaging.subscribe_public(
                    netuid,
                    channel_id=channel_id,
                    authors=[from_addr] if from_addr is not None else None,
                    since=since,
                    limit=limit,
                )
            )
            async for event in stream:
                if event.kind == "page" and event.page is not None:
                    for msg in reversed(event.page.messages):
                        _emit_live_message(app_ctx, msg, show_channel=show_channel)
                elif event.kind == "message" and event.message is not None:
                    _emit_live_message(app_ctx, event.message, show_channel=show_channel)

        with contextlib.suppress(KeyboardInterrupt):
            app_ctx.run(_stream)
        return

    page = app_ctx.run(
        lambda client: (
            client.messaging.read_by_author([from_addr], since=since, limit=limit)
            if by_author_global and from_addr is not None
            else client.messaging.read_public(
                netuid,
                channel_id=channel_id,
                authors=[from_addr] if from_addr is not None else None,
                since=since,
                limit=limit,
            )
        )
    )
    title = f"posts by {author_filter}" if by_author_global else _space_label(netuid, channel_id)
    _print_messages(app_ctx, title, page.messages, show_channel=show_channel)


@app.command("spaces")
@with_globals
def list_spaces(ctx: typer.Context):
    """List all live public messaging spaces, channels, and posting rules."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    spaces = app_ctx.run(lambda client: client.messaging.spaces())
    rows = []
    records = []
    for sp in spaces:
        ch_summary = ", ".join(f"#{ch.id} {ch.name} ({ch.post})" for ch in sp.channels)
        space_cell: Any = (
            "general" if sp.netuid is None else app_ctx.output.subnet_text(sp.netuid, symbol=False)
        )
        owner_cell: Any = app_ctx.output.account_text(sp.owner, kind="coldkey") if sp.owner else "—"
        rows.append([space_cell, owner_cell, str(len(sp.moderators)), ch_summary])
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
        None, help="Account to inspect quota for (defaults to the configured wallet)."
    ),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Inspect the wallet hotkey when no account is given."
    ),
):
    """Show statement-store sync status and an account's byte quota."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    addr = _resolve_optional_account(app_ctx, "account", account)
    if addr is None:
        try:
            w = app_ctx.wallet()
            pub = w.hotkeypub if use_hotkey else w.coldkeypub
            addr = pub.ss58_address
        except Exception:
            addr = None

    st = app_ctx.run(lambda client: client.messaging.status(addr))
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
    netuid: Optional[int] = typer.Option(
        None, "--netuid", "-s", help="Subnet netuid (omit for the general space)."
    ),
    author: Optional[str] = typer.Option(
        None, "--author", help="Moderator account to act as when signing with a Messaging proxy."
    ),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Sign with the wallet hotkey instead of coldkey."
    ),
):
    """Remove a public message as a space moderator."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    author_addr = _resolve_optional_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    sent = app_ctx.run(
        lambda client: client.messaging.remove_message(kp, netuid, message_id, author=author_addr)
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
    netuid: Optional[int] = typer.Option(
        None, "--netuid", "-s", help="Subnet netuid (omit for the general space)."
    ),
    unban: bool = typer.Option(False, "--unban", help="Lift an existing ban instead of banning."),
    author: Optional[str] = typer.Option(
        None, "--author", help="Moderator account to act as when signing with a Messaging proxy."
    ),
    use_hotkey: bool = typer.Option(
        False, "--use-hotkey", help="Sign with the wallet hotkey instead of coldkey."
    ),
):
    """Ban or unban an account in a public space."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    target_addr = app_ctx.resolve_account("account", account)
    assert target_addr is not None
    author_addr = _resolve_optional_account(app_ctx, "author", author)
    kp = _unlock_signer(app_ctx, use_hotkey=use_hotkey)
    sent = app_ctx.run(
        lambda client: client.messaging.ban(
            kp, netuid, target_addr, active=not unban, author=author_addr
        )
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
def mod_bans(
    ctx: typer.Context,
    netuid: Optional[int] = typer.Option(
        None, "--netuid", "-s", help="Subnet netuid (omit for the general space)."
    ),
):
    """List active banned accounts in a public space."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    bans = app_ctx.run(lambda client: client.messaging.active_bans(netuid))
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
        ..., help="Delegate key (SS58, wallet name, or address-book name) to authorize or revoke."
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
    netuid: Optional[int] = typer.Option(
        None, "--netuid", "-s", help="Subnet netuid (omit for the general space; root-only)."
    ),
    moderators: Optional[str] = typer.Option(
        None,
        "--moderators",
        help="Comma-separated or JSON list of extra moderator addresses/names.",
    ),
):
    """Configure channels and moderators for a public messaging space."""
    app_ctx: AppContext = ctx_of(ctx)
    _register_book_names(app_ctx)
    parsed_channels = _parse_channels_arg(channels)
    resolved_mods = _parse_moderators_arg(app_ctx, moderators)
    app_ctx.submit(
        SetMessagingSpace(netuid=netuid, channels=parsed_channels, moderators=resolved_mods)
    )
