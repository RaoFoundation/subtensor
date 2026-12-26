"""Tests for Python messaging SDK (public, DMs, proxies, private groups) and btcli message."""

from __future__ import annotations

import asyncio
import json

import pytest
from bittensor_core import CRYPTO_ED25519, CRYPTO_SR25519, Keypair
from typer.testing import CliRunner

import bittensor as bt
from bittensor.cli.context import AppContext
from bittensor.cli.main import app
from bittensor.messaging import (
    AccountStatus,
    GroupInfo,
    MessagePage,
    MessagingError,
    SentStatement,
    StatementStatus,
    SubmitResult,
    VerifiedMessage,
)
from bittensor.reads.messaging import MessagingChannelInfo, MessagingSpaceInfo


@pytest.mark.asyncio
async def test_dm_proxy_resolution_private_groups_and_subscriptions():
    genesis = "0x" + "11" * 32
    space_hex = "0x" + "aa" * 32
    alice = Keypair.create_from_seed(bytes([1] * 32), CRYPTO_SR25519)
    coldkey_b = Keypair.create_from_seed(bytes([2] * 32), CRYPTO_SR25519)
    proxy_b = Keypair.create_from_seed(bytes([3] * 32), CRYPTO_ED25519)
    coldkey_c = Keypair.create_from_seed(bytes([4] * 32), CRYPTO_SR25519)
    delegating = (coldkey_b.ss58_address, coldkey_c.ss58_address)

    stored: list[str] = []
    page_size = 500

    class FakeSubstrate:
        async def block_hash(self, _n: int) -> str:
            return genesis

        async def finalized_block_number(self) -> int:
            return 0

        async def query(self, pallet: str, item: str, params: list, *, block_hash: str) -> object:
            if pallet == "Proxy" and item == "Proxies" and params[0] in delegating:
                return (
                    [{"delegate": proxy_b.ss58_address, "proxy_type": "Messaging", "delay": 0}],
                    0,
                )
            return ([], 0)

        async def rpc_request(self, method: str, params: list) -> object:
            if method == "statement_submit":
                stored.append(params[0])
                return "new"
            if method == "statement_read":
                start = params[0].get("before", [0])[0]
                end = start + page_size
                return {
                    "statements": stored[start:end],
                    "nextCursor": [end, "0x" + "00" * 32],
                    "truncated": end < len(stored),
                }
            raise AssertionError(f"unexpected rpc {method}")

        async def rpc_subscribe(self, _sub: str, _params: list, _unsub: str):
            yield {"page": {"statements": stored[:1], "nextCursor": None, "truncated": False}}
            yield {"caughtUp": True}
            for raw in stored[1:]:
                yield {"statement": raw}

        async def runtime_call(self, api: str, method: str, params: list) -> object:
            if api == "MessagingRuntimeApi" and method == "messaging_can_sign":
                return params[0] == params[1] or (
                    params[0] in delegating and params[1] == proxy_b.ss58_address
                )
            return False

    class FakeClient:
        _substrate = FakeSubstrate()

        async def runtime(self, item: object, params: list) -> object:
            return await self._substrate.runtime_call(item.container, item.name, params)

    msg = bt.Messaging(FakeClient())

    # 1. Cross-scheme sr25519 -> ed25519 ProxyType::Messaging DM roundtrip
    await msg.send_dm(alice, coldkey_b.ss58_address, "hello offline coldkey")
    inbox = await msg.read_inbox(proxy_b)
    assert [m.text for m in inbox.messages] == ["hello offline coldkey"]

    await msg.send_dm(
        proxy_b, alice.ss58_address, "reply from proxy", author=coldkey_b.ss58_address
    )
    thread = await msg.read_dm(alice, coldkey_b.ss58_address)
    assert {m.text for m in thread.messages} == {"hello offline coldkey", "reply from proxy"}

    # Accounts sharing one delegate keep separate threads on both ends
    await msg.send_dm(alice, coldkey_c.ss58_address, "to carol")
    for author, texts in (
        (coldkey_b, {"hello offline coldkey", "reply from proxy"}),
        (coldkey_c, {"to carol"}),
    ):
        account = author.ss58_address
        for thread in (
            await msg.read_dm(alice, account),
            await msg.read_dm(proxy_b, alice.ss58_address, author=account),
        ):
            assert {m.text for m in thread.messages} == texts
            assert {m.author for m in thread.messages} | {m.recipient for m in thread.messages} == {
                alice.ss58_address,
                account,
            }

    # 2. Symmetric-key encrypted private group + invite via DM + subscription
    stored.clear()
    group = await msg.create_group()
    await msg.invite_group(alice, coldkey_b.ss58_address, group.group_key, name="ops")
    inv_page = await msg.read_inbox(proxy_b)
    invite = json.loads(inv_page.messages[0].text or "{}")
    assert invite == {"type": "group_invite", "groupKey": group.group_key, "name": "ops"}

    stored.clear()
    await msg.send_group(alice, group.group_key, "first group msg")
    await msg.send_group(
        proxy_b, group.group_key, "second group msg", author=coldkey_b.ss58_address
    )
    gpage = await msg.read_group(group.group_key)
    assert {m.text for m in gpage.messages} == {"first group msg", "second group msg"}

    events = [ev async for ev in msg.subscribe_group(group.group_key)]
    assert [e.kind for e in events] == ["page", "caughtUp", "message"]
    assert events[0].page.messages[0].text == "first group msg"
    assert events[2].message.text == "second group msg"

    # 3. Public message + reply/binary envelope + subscription + moderation
    stored.clear()
    sent = await msg.send_public(alice, space_hex, "public post", channel_id=0)
    await msg.send_public(
        alice, space_hex, "reply text", channel_id=0, reply_to=sent.id, meta={"tag": "release"}
    )
    await msg.send_public(alice, space_hex, b"\xff\xfe\x01", channel_id=0, meta={"bin": True})
    pub_events = [ev async for ev in msg.subscribe_public(space_hex, channel_id=0)]
    assert pub_events[0].page.messages[0].text == "public post"
    assert pub_events[2].message.text == "reply text"
    assert pub_events[2].message.reply_to == sent.id
    assert pub_events[2].message.meta == {"tag": "release"}
    assert pub_events[3].message.data == b"\xff\xfe\x01" and pub_events[3].message.text is None
    assert pub_events[3].message.meta == {"bin": True}

    # Self-DM must not leak into a peer's two-way thread
    stored.clear()
    await msg.send_dm(alice, alice.ss58_address, "self note")
    await msg.send_dm(alice, coldkey_b.ss58_address, "to bob")
    assert [m.text for m in (await msg.read_dm(alice, coldkey_b.ss58_address)).messages] == [
        "to bob"
    ]
    assert [m.text for m in (await msg.read_dm(alice, alice.ss58_address)).messages] == [
        "self note"
    ]

    # 4. Replaceable records & malformed _samp envelopes
    stored.clear()
    rec_topic = "0x" + "ee" * 32
    await msg.put_record(alice, rec_topic, "card", json.dumps({"name": "Alice"}))
    await msg.put_record(coldkey_b, rec_topic, "card", json.dumps({"name": "Impostor"}))
    recs = await msg.read_records(rec_topic, authors=[alice.ss58_address], slot="card")
    assert len(recs) == 1 and recs[0].json == {"name": "Alice"}
    page_size = 1
    assert len(await msg.read_records(rec_topic, slot="card")) == 2
    page_size = 500

    # Malformed _samp envelopes (surrogates, no-text delete, deep nesting) never crash reads
    stored.clear()
    await msg.send_public(alice, space_hex, '{"_samp":1,"text":"\\ud800"}', channel_id=0)
    await msg.send_public(
        alice,
        space_hex,
        '{"_samp":1,"kind":"delete","meta":{"target":"0x' + "11" * 32 + '"}}',
        channel_id=0,
    )
    nested = '{"_samp":' + "[" * 15_000
    await msg.send_public(alice, space_hex, nested, channel_id=0)
    mal_page = await msg.read_public(space_hex, channel_id=0)
    assert len(mal_page.messages) == 3 and mal_page.messages[2].text == nested
    assert mal_page.messages[1].kind == "delete" and mal_page.messages[1].text is None

    stored.clear()
    await msg.ban(alice, space_hex, coldkey_b.ss58_address, active=True)
    assert await msg.active_bans(space_hex) == [coldkey_b.ss58_address]
    await msg.remove_message(alice, space_hex, sent.id)

    # Wrong key fails to decrypt private group
    other_group = await msg.create_group()
    assert (await msg.read_group(other_group.group_key)).messages == []

    # Invalid hex rejected cleanly
    with pytest.raises(MessagingError):
        await msg.verify_statement("0x1234")


def test_btcli_msg_commands_and_escaping(monkeypatch, tmp_path):
    monkeypatch.setenv("BTCLI_GROUPS_PATH", str(tmp_path / "groups.json"))
    alice = Keypair.create_from_uri("//Alice")
    bob = Keypair.create_from_uri("//Bob")
    calls: list[tuple[str, tuple, dict]] = []
    submitted: list[object] = []

    sample_msg = VerifiedMessage(
        id="0x" + "ab" * 32,
        author=alice.ss58_address,
        author_hex="0x" + bytes(alice.public_key).hex(),
        signer="0x" + bytes(alice.public_key).hex(),
        time_ms=1_700_000_000_000,
        data=b"[/nope] [red]lit[/red]\n\x1b[31mraw\x1b[0m",
        space_id="0x" + "cc" * 32,
        channel_id=2,
    )
    sample_sent = SentStatement(id="0x" + "11" * 32, raw="0x00", result=SubmitResult(status="new"))

    class FakeMessaging:
        async def send_dm(self, kp, recipient, data, **kw):
            calls.append(("send_dm", (kp.ss58_address, recipient, data), kw))
            return sample_sent

        async def read_inbox(self, kp, **kw):
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

        async def read_dm(self, kp, peer, **kw):
            calls.append(("read_dm", (kp.ss58_address, peer), kw))
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

        async def send_public(self, kp, space, data, **kw):
            calls.append(("send_public", (space, data), kw))
            return sample_sent

        async def read_public(self, space, **kw):
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

        async def read_by_author(self, authors, **kw):
            calls.append(("read_by_author", (list(authors),), kw))
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

        async def spaces(self):
            return [
                MessagingSpaceInfo(
                    netuid=None,
                    id="0x" + "aa" * 32,
                    owner=None,
                    channels=(MessagingChannelInfo(id=0, name="general", post="Staked"),),
                    moderators=(),
                )
            ]

        async def status(self, account=None):
            return StatementStatus(
                archive=False,
                retention_ms=30 * 86_400_000,
                max_store_bytes=16 * 1024**3,
                global_bytes=1024,
                caught_up=True,
                account=AccountStatus(512, 262_144, 261_632, 262_144) if account else None,
            )

        async def create_group(self):
            return GroupInfo(group_key="0x" + "77" * 32, topic="0x" + "88" * 32)

        async def invite_group(self, kp, recipient, key, **kw):
            calls.append(("invite_group", (recipient, key), kw))
            return sample_sent

        async def send_group(self, kp, key, data, **kw):
            calls.append(("send_group", (key, data), kw))
            return sample_sent

        async def read_group(self, key, **kw):
            calls.append(("read_group", (key,), kw))
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

    class FakeClient:
        messaging = FakeMessaging()

    monkeypatch.setattr(AppContext, "run", lambda self, work: asyncio.run(work(FakeClient())))
    monkeypatch.setattr(AppContext, "_unlock_coldkey", lambda self, _w: alice)
    monkeypatch.setattr(AppContext, "submit", lambda self, intent, **kw: submitted.append(intent))
    monkeypatch.setattr("bittensor.cli.commands.messaging.confirm_wallet", lambda *a, **kw: None)
    monkeypatch.setattr(AppContext, "wallet", lambda self: type("W", (), {"coldkeypub": alice})())

    runner = CliRunner()

    # Stdin DM (also exercises hidden `msg` alias), inbox --author guard, and global author read
    res = runner.invoke(app, ["message", "dm", bob.ss58_address, "-", "--json"], input="from stdin")
    assert res.exit_code == 0 and calls[-1][1][2] == "from stdin"
    res = runner.invoke(app, ["msg", "dm", bob.ss58_address, "alias check", "--json"])
    assert res.exit_code == 0 and calls[-1][1][2] == "alias check"

    res = runner.invoke(app, ["message", "inbox", "--author", alice.ss58_address])
    assert res.exit_code == 2

    res = runner.invoke(app, ["message", "read", "--from", alice.ss58_address, "--json"])
    assert res.exit_code == 0 and calls[-1][0] == "read_by_author"

    # Human output is borderless and escapes untrusted markup + ESC bytes
    res = runner.invoke(app, ["message", "read", "--netuid", "1", "--all-channels"])
    assert res.exit_code == 0, res.output
    assert "┏" not in res.output and "┃" not in res.output
    assert (
        "[/nope] [red]lit[/red]" in res.output and "\x1b" not in res.output and "#2" in res.output
    )

    # Private group CLI flow using local group book (no hex key pasting) + inbox auto-join
    gkey = "0x" + "77" * 32
    assert runner.invoke(app, ["message", "group", "create", "ops", "--json"]).exit_code == 0
    assert runner.invoke(app, ["message", "group", "list"]).exit_code == 0
    assert runner.invoke(app, ["message", "group", "list", "--json"]).exit_code == 0
    assert (
        runner.invoke(app, ["message", "group", "invite", "ops", bob.ss58_address]).exit_code == 0
    )
    assert (
        calls[-1][0] == "invite_group" and calls[-1][1][1] == gkey and calls[-1][2]["name"] == "ops"
    )
    assert runner.invoke(app, ["message", "group", "send", "ops", "hi group"]).exit_code == 0
    assert runner.invoke(app, ["message", "group", "read", "ops", "--json"]).exit_code == 0
    assert runner.invoke(app, ["message", "group", "remove", "ops"]).exit_code == 0

    # Auto-join from an encrypted DM invite requires --from; the newest invite per name wins
    invites = [
        VerifiedMessage(
            id="0x" + "cc" * 32,
            author=alice.ss58_address,
            author_hex="0x" + alice.public_key.hex(),
            signer="0x" + alice.public_key.hex(),
            time_ms=1_700_000_000_000,
            data=json.dumps({"type": "group_invite", "groupKey": key, "name": "ops"}).encode(),
        )
        for key in (gkey, "0x" + "66" * 32)
    ]
    FakeMessaging.read_dm = lambda self, kp, peer, **kw: asyncio.sleep(
        0, result=MessagePage(messages=invites, next_cursor=None, truncated=False)
    )
    assert runner.invoke(app, ["message", "group", "join", "--json"]).exit_code == 2
    join = ["message", "group", "join", "--from", alice.ss58_address, "--force", "--json"]
    res = runner.invoke(app, join)
    assert res.exit_code == 0, res.output
    assert [j["name"] for j in json.loads(res.output)["joined"]] == ["ops"]
    assert json.loads((tmp_path / "groups.json").read_text())[0]["key"] == gkey
    assert ((tmp_path / "groups.json").stat().st_mode & 0o777) == 0o600
    assert runner.invoke(app, ["message", "group", "send", "ops", "joined!"]).exit_code == 0

    # Delegate & configure
    assert runner.invoke(app, ["message", "delegate", bob.ss58_address]).exit_code == 0
    assert submitted[-1].op == "add_proxy" and submitted[-1].proxy_type == "Messaging"
    res = runner.invoke(
        app,
        [
            "message",
            "configure",
            "--netuid",
            "1",
            "--channels",
            '[{"id":0,"name":"general","post":"Staked"}]',
            "--moderators",
            bob.ss58_address,
        ],
    )
    assert res.exit_code == 0 and submitted[-1].op == "set_messaging_space"


@pytest.mark.asyncio
async def test_lag_error_reconnects_and_retired_direct_signer_rejected():
    from bittensor._transport.errors import SubstrateRequestException
    from bittensor._transport.interface import SubstrateConnection
    from bittensor.result import chain_error_from_substrate_request

    # Verify subscribe_rpc turns bare-string jsonrpsee `params.error` into a request exception.
    unsubbed = False

    class FakeSub:
        def __aiter__(self):
            async def _gen():
                yield {"error": "statement subscription lagged"}

            return _gen()

        async def unsubscribe(self):
            nonlocal unsubbed
            unsubbed = True

    class FakeSession:
        async def subscribe(self, _m, _p, _u):
            return FakeSub()

    conn = object.__new__(SubstrateConnection)
    conn._session = FakeSession()
    with pytest.raises(SubstrateRequestException, match="statement subscription lagged"):
        async for _ in conn.subscribe_rpc("statement_subscribe", [{}], "statement_unsubscribe"):
            pass
    assert unsubbed

    genesis = "0x" + "11" * 32
    space_hex = "0x" + "aa" * 32
    alice = Keypair.create_from_seed(bytes([1] * 32), CRYPTO_SR25519)
    bob = Keypair.create_from_seed(bytes([2] * 32), CRYPTO_SR25519)
    stored: list[str] = []
    attempts = 0
    since_seen: list[int] = []
    retired = {alice.ss58_address}

    class FakeSubstrate:
        async def block_hash(self, _n: int) -> str:
            return genesis

        async def rpc_request(self, method: str, params: list) -> object:
            if method == "statement_submit":
                stored.append(params[0])
                return "new"
            if method == "statement_read":
                return {"statements": list(stored), "nextCursor": None, "truncated": False}
            raise AssertionError(method)

        async def rpc_subscribe(self, _sub: str, params: list, _unsub: str):
            nonlocal attempts
            attempts += 1
            since_seen.append(params[0]["since"])
            if attempts == 1:
                raise chain_error_from_substrate_request(
                    SubstrateRequestException(
                        {"error": {"code": -32000, "message": "subscription lagged"}}
                    )
                )
            yield {"page": {"statements": list(stored), "nextCursor": None, "truncated": False}}
            yield {"caughtUp": True}

        async def runtime_call(self, api: str, method: str, params: list) -> object:
            if api == "MessagingRuntimeApi" and method == "messaging_can_sign":
                return params[0] == params[1] and params[1] not in retired
            return False

    class FakeClient:
        _substrate = FakeSubstrate()

        async def runtime(self, item: object, params: list) -> object:
            return await self._substrate.runtime_call(item.container, item.name, params)

    msg = bt.Messaging(FakeClient())
    await msg.send_public(alice, space_hex, "retired classical key")
    await msg.send_public(bob, space_hex, "active key")

    # Direct signer rejected by messaging_can_sign is filtered out on read.
    page = await msg.read_public(space_hex)
    assert [m.text for m in page.messages] == ["active key"]

    # Retryable -32000 subscription lag error reconnects from no earlier than the caller's `since`
    # and delivers Bob's message.
    seen = []
    async for ev in msg.subscribe_public(space_hex, since=1_700_000_000_000):
        if ev.kind == "message" and ev.message is not None:
            seen.append(ev.message.text)
            break
    assert since_seen == [1_700_000_000_000] * 2
    assert seen == ["active key"]

    # Permanent -32603 wrapped by _substrate (`raise ... from e`) is not retried.
    from bittensor.messaging import _is_permanent_rpc_error

    def _wrap(code: int, message: str) -> Exception:
        raw = SubstrateRequestException({"error": {"code": code, "message": message}})
        err = chain_error_from_substrate_request(raw)
        err.__cause__ = raw
        return err

    assert _is_permanent_rpc_error(_wrap(-32603, "db failed"))
    assert not _is_permanent_rpc_error(_wrap(-32000, "lagged"))
