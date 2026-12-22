"""Unit tests for the wallet-native Python messaging SDK."""

from __future__ import annotations

import time

import bittensor_core as _core
import pytest

import bittensor as bt
from bittensor.messaging import (
    MessagingError,
    StatementStatus,
    VerifiedModAction,
    _account_hex,
    _call_core,
    _fold_active_bans,
    _resolve_before,
    filter_authors,
    filter_ids,
    filter_scopes,
    scope_moderation,
    scope_private,
    scope_public,
)
from bittensor.sp_core import CRYPTO_ED25519, CRYPTO_SR25519, ss58_encode


def test_public_and_universal_dm_roundtrip():
    genesis = "0x" + "22" * 32
    sr_a = _core.Keypair.create_from_seed(b"\x11" * 32, crypto_type=CRYPTO_SR25519)
    sr_b = _core.Keypair.create_from_seed(b"\x22" * 32, crypto_type=CRYPTO_SR25519)
    ed_a = _core.Keypair.create_from_seed(b"\x33" * 32, crypto_type=CRYPTO_ED25519)
    ed_b = _core.Keypair.create_from_seed(b"\x44" * 32, crypto_type=CRYPTO_ED25519)
    outsider = _core.Keypair.create_from_seed(b"\x55" * 32, crypto_type=CRYPTO_SR25519)

    space_hex = _call_core("derive.space_id", {"genesis": genesis})["spaceId"]
    now_ms = int(time.time() * 1000)

    # Direct sr25519, proxy-signed, and direct ed25519 public messages.
    for kp, author in [(sr_a, None), (sr_b, _account_hex(sr_a.ss58_address)), (ed_a, None)]:
        payload = {
            "genesis": genesis,
            "space": space_hex,
            "channelId": 0,
            "timeMs": now_ms,
            "data": "0x" + b"hello".hex(),
        }
        if author is not None:
            payload["author"] = author
        pub = _call_core("public.build_message", payload, kp)
        opened = _call_core(
            "public.open_message",
            {"genesis": genesis, "raw": pub["raw"], "space": space_hex, "channelId": 0},
        )
        assert bytes.fromhex(opened["data"][2:]) == b"hello"

    # Universal zero-setup DMs across all 4 sr25519/ed25519 pairs.
    for sender, recipient in [(sr_a, sr_b), (sr_a, ed_b), (ed_a, sr_b), (ed_a, ed_b)]:
        recip_hex = _account_hex(recipient.ss58_address)
        dm = _call_core(
            "dm.build_message",
            {
                "genesis": genesis,
                "recipient": recip_hex,
                "timeMs": now_ms + 1,
                "data": "0x" + b"universal dm".hex(),
            },
            sender,
        )
        opened_in = _call_core("dm.open_message", {"genesis": genesis, "raw": dm["raw"]}, recipient)
        assert bytes.fromhex(opened_in["data"][2:]) == b"universal dm"
        opened_out = _call_core(
            "dm.open_message",
            {"genesis": genesis, "raw": dm["raw"], "recipient": recip_hex},
            sender,
        )
        assert bytes.fromhex(opened_out["data"][2:]) == b"universal dm"
        with pytest.raises(MessagingError):
            _call_core("dm.open_message", {"genesis": genesis, "raw": dm["raw"]}, outsider)


def test_filter_builders_proxy_type_and_catalog_registration():
    sp = "0x" + "aa" * 32
    assert scope_public(sp, 2) == {"kind": "public", "space": sp, "channelId": 2}
    assert scope_moderation(sp) == {"kind": "moderation", "space": sp}
    assert scope_private(sp) == {"kind": "private", "topic": sp}
    assert filter_ids([sp]) == {"type": "ids", "ids": [sp]}
    flt = filter_scopes([scope_public(sp, 0)], limit=25)
    assert flt["type"] == "scopes" and flt["limit"] == 25

    assert "set_messaging_space" in bt.intents.REGISTRY
    assert "messaging_spaces" in bt.reads.REGISTRY
    assert "messaging_can_sign" in bt.reads.REGISTRY
    assert "messaging_budget" in bt.reads.REGISTRY
    assert "messaging_can_post" in bt.reads.REGISTRY
    assert "Messaging" in bt.intents.proxy.PROXY_TYPES

    acct = ss58_encode(b"\xbb" * 32, 42)
    acct_hex = "0x" + "bb" * 32
    af = filter_authors(acct, since=100, until=200, limit=10)
    assert af == {
        "type": "authors",
        "authors": [acct_hex],
        "since": 100,
        "before": [201, "0x" + "00" * 32],
        "limit": 10,
    }
    assert _resolve_before(cursor=(150, sp), until=200) == (150, sp)
    assert _resolve_before(cursor=(250, sp), until=200) == (201, "0x" + "00" * 32)

    st = StatementStatus.from_rpc(
        {
            "archive": True,
            "retentionMs": 2592000000,
            "maxStoreBytes": 16_000_000_000,
            "globalBytes": 4096,
            "diskHorizonMs": 0,
            "caughtUp": True,
            "account": {
                "usedBytes": 1000,
                "budgetBytes": 5000,
                "remainingBytes": 4000,
                "tokenBucketBytes": 5000,
            },
        }
    )
    assert st.archive and st.account is not None and st.account.remaining_bytes == 4000

    acct2 = ss58_encode(b"\xcc" * 32, 42)
    bans = _fold_active_bans(
        [
            VerifiedModAction(
                id="0x" + "10" * 32,
                author=acct,
                author_hex=acct_hex,
                signer=acct_hex,
                time_ms=10,
                action={"kind": "ban", "account": acct, "active": True},
            ),
            VerifiedModAction(
                id="0x" + "11" * 32,
                author=acct,
                author_hex=acct_hex,
                signer=acct_hex,
                time_ms=20,
                action={"kind": "ban", "account": acct, "active": False},
            ),
            VerifiedModAction(
                id="0x" + "12" * 32,
                author=acct,
                author_hex=acct_hex,
                signer=acct_hex,
                time_ms=30,
                action={"kind": "ban", "account": acct2, "active": True},
            ),
        ]
    )
    assert bans == [acct2]


@pytest.mark.asyncio
async def test_proxy_encryption_key_resolution_for_dms():
    genesis = "0x" + "55" * 32
    alice = _core.Keypair.create_from_seed(b"\x11" * 32, crypto_type=CRYPTO_SR25519)
    coldkey_b = _core.Keypair.create_from_seed(b"\x22" * 32, crypto_type=CRYPTO_SR25519)
    proxy_b = _core.Keypair.create_from_seed(b"\x33" * 32, crypto_type=CRYPTO_ED25519)

    stored: list[str] = []

    class FakeSubstrate:
        async def block_hash(self, _n: int) -> str:
            return genesis

        async def query(self, pallet: str, item: str, params: list) -> object:
            if pallet == "Proxy" and item == "Proxies" and params == [coldkey_b.ss58_address]:
                return (
                    [
                        {
                            "delegate": proxy_b.ss58_address,
                            "proxy_type": "Messaging",
                            "delay": 0,
                        }
                    ],
                    0,
                )
            return ([], 0)

        async def rpc_request(self, method: str, params: list) -> object:
            if method == "statement_submit":
                stored.append(params[0])
                return "new"
            if method == "statement_read":
                return {"statements": list(stored), "nextCursor": None, "truncated": False}
            raise AssertionError(f"unexpected rpc {method}")

        async def runtime_call(self, api: str, method: str, params: list) -> object:
            if api == "MessagingRuntimeApi" and method == "messaging_can_sign":
                return params == [coldkey_b.ss58_address, proxy_b.ss58_address]
            return False

    class FakeClient:
        _substrate = FakeSubstrate()

        async def runtime(self, item: object, params: list) -> object:
            return await self._substrate.runtime_call(item.container, item.name, params)

    msg = bt.Messaging(FakeClient())

    # Alice (sr25519) DMs Coldkey B; protocol resolves ed25519 Proxy B automatically.
    await msg.send_dm(alice, coldkey_b.ss58_address, "hello offline coldkey")
    inbox = await msg.read_inbox(proxy_b)
    assert len(inbox.messages) == 1
    assert inbox.messages[0].text == "hello offline coldkey"
    assert inbox.messages[0].author == alice.ss58_address

    # Proxy B (ed25519) replies as Coldkey B; Alice reads bidirectional thread by Coldkey B.
    await msg.send_dm(
        proxy_b,
        alice.ss58_address,
        "reply from ed25519 proxy",
        author=coldkey_b.ss58_address,
    )
    thread = await msg.read_dm(alice, coldkey_b.ss58_address)
    assert {m.text for m in thread.messages} == {
        "hello offline coldkey",
        "reply from ed25519 proxy",
    }


def test_btcli_msg_commands(tmp_path, monkeypatch):
    import asyncio
    import json

    from bittensor_core import Keypair
    from typer.testing import CliRunner

    from bittensor.cli.context import AppContext
    from bittensor.cli.main import app
    from bittensor.messaging import (
        AccountStatus,
        MessagePage,
        SentStatement,
        StatementStatus,
        SubmitResult,
        VerifiedMessage,
    )
    from bittensor.reads.messaging import MessagingChannelInfo, MessagingSpaceInfo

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
        data=b"hello world",
        space_id="0x" + "cc" * 32,
        channel_id=0,
    )
    sample_sent = SentStatement(id="0x" + "11" * 32, raw="0x00", result=SubmitResult(status="new"))

    class FakeMessaging:
        async def send_dm(self, kp, recipient, data, **kw):
            calls.append(("send_dm", (kp.ss58_address, recipient, data), kw))
            return sample_sent

        async def read_inbox(self, kp, **kw):
            calls.append(("read_inbox", (kp.ss58_address,), kw))
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

        async def read_dm(self, kp, peer, **kw):
            calls.append(("read_dm", (kp.ss58_address, peer), kw))
            return MessagePage(messages=[sample_msg], next_cursor=None, truncated=False)

        async def send_public(self, kp, space, data, **kw):
            calls.append(("send_public", (kp.ss58_address, space, data), kw))
            return sample_sent

        async def read_public(self, space, **kw):
            calls.append(("read_public", (space,), kw))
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
                ),
                MessagingSpaceInfo(
                    netuid=1,
                    id="0x" + "bb" * 32,
                    owner=alice.ss58_address,
                    channels=(MessagingChannelInfo(id=0, name="general", post="Staked"),),
                    moderators=(bob.ss58_address,),
                ),
            ]

        async def status(self, account=None):
            return StatementStatus(
                archive=False,
                retention_ms=30 * 86_400_000,
                max_store_bytes=16 * 1024**3,
                global_bytes=1024,
                disk_horizon_ms=0,
                caught_up=True,
                account=AccountStatus(
                    used_bytes=512,
                    budget_bytes=262_144,
                    remaining_bytes=261_632,
                    token_bucket_bytes=262_144,
                )
                if account
                else None,
            )

        async def remove_message(self, kp, space, target_id, **kw):
            calls.append(("remove_message", (kp.ss58_address, space, target_id), kw))
            return sample_sent

        async def ban(self, kp, space, account, **kw):
            calls.append(("ban", (kp.ss58_address, space, account), kw))
            return sample_sent

        async def active_bans(self, space=None, **kw):
            calls.append(("active_bans", (space,), kw))
            return [bob.ss58_address]

    class FakeClient:
        messaging = FakeMessaging()

    def fake_run(self, work):
        return asyncio.run(work(FakeClient()))

    monkeypatch.setattr(AppContext, "run", fake_run)
    monkeypatch.setattr(AppContext, "_unlock_coldkey", lambda self, _w: alice)
    monkeypatch.setattr(AppContext, "submit", lambda self, intent, **kw: submitted.append(intent))
    monkeypatch.setattr("bittensor.cli.commands.messaging.confirm_wallet", lambda *a, **kw: None)
    monkeypatch.setattr(AppContext, "wallet", lambda self: type("W", (), {"coldkeypub": alice})())

    runner = CliRunner()

    # Aliases work
    for alias in ("msg", "message", "messaging"):
        res = runner.invoke(app, [alias, "--help"])
        assert res.exit_code == 0, res.output

    # DM send (with stdin) and inbox / thread reads
    res = runner.invoke(app, ["msg", "dm", bob.ss58_address, "-", "--json"], input="secret hi")
    assert res.exit_code == 0, res.output
    assert json.loads(res.output)["recipient"] == bob.ss58_address
    assert calls[-1][0] == "send_dm" and calls[-1][1][2] == "secret hi"

    res = runner.invoke(app, ["msg", "inbox", "--json"])
    assert res.exit_code == 0, res.output
    assert json.loads(res.output)[0]["text"] == "hello world"
    assert calls[-1][0] == "read_inbox"

    res = runner.invoke(app, ["msg", "inbox", bob.ss58_address, "--json"])
    assert res.exit_code == 0, res.output
    assert calls[-1][0] == "read_dm" and calls[-1][1][1] == bob.ss58_address

    # Public send, space read, and global author read
    res = runner.invoke(app, ["msg", "send", "hi sn1", "--netuid", "1", "--channel", "0", "--json"])
    assert res.exit_code == 0, res.output
    assert calls[-1][0] == "send_public" and calls[-1][1][1] == 1

    res = runner.invoke(app, ["msg", "read", "--netuid", "1", "--json"])
    assert res.exit_code == 0, res.output
    assert calls[-1][0] == "read_public" and calls[-1][1][0] == 1

    res = runner.invoke(app, ["msg", "read", "--from", alice.ss58_address, "--json"])
    assert res.exit_code == 0, res.output
    assert calls[-1][0] == "read_by_author" and calls[-1][1][0] == [alice.ss58_address]

    # Spaces & status
    res = runner.invoke(app, ["msg", "spaces", "--json"])
    assert res.exit_code == 0, res.output
    assert len(json.loads(res.output)) == 2

    res = runner.invoke(app, ["msg", "status", "--json"])
    assert res.exit_code == 0, res.output
    st = json.loads(res.output)
    assert st["caught_up"] is True and st["account"]["used_bytes"] == 512

    # Moderation
    res = runner.invoke(app, ["msg", "remove", sample_msg.id, "--netuid", "1", "--json"])
    assert res.exit_code == 0, res.output
    assert calls[-1][0] == "remove_message"

    res = runner.invoke(app, ["msg", "ban", bob.ss58_address, "--netuid", "1", "--unban", "--json"])
    assert res.exit_code == 0, res.output
    assert calls[-1][0] == "ban" and calls[-1][2]["active"] is False

    res = runner.invoke(app, ["msg", "bans", "--netuid", "1", "--json"])
    assert res.exit_code == 0, res.output
    assert json.loads(res.output) == [{"account": bob.ss58_address}]

    # On-chain delegate & configure
    res = runner.invoke(app, ["msg", "delegate", bob.ss58_address])
    assert res.exit_code == 0, res.output
    assert submitted[-1].op == "add_proxy" and submitted[-1].proxy_type == "Messaging"

    res = runner.invoke(app, ["msg", "delegate", bob.ss58_address, "--remove"])
    assert res.exit_code == 0, res.output
    assert submitted[-1].op == "remove_proxy" and submitted[-1].proxy_type == "Messaging"

    res = runner.invoke(
        app,
        [
            "msg",
            "configure",
            "--netuid",
            "1",
            "--channels",
            '[{"id":0,"name":"general","post":"Staked"}]',
            "--moderators",
            bob.ss58_address,
        ],
    )
    assert res.exit_code == 0, res.output
    assert submitted[-1].op == "set_messaging_space"
    assert submitted[-1].moderators == [bob.ss58_address]

    # Human output is borderless and escapes untrusted markup + control bytes safely.
    tricky = VerifiedMessage(
        id="0x" + "ef" * 32,
        author=alice.ss58_address,
        author_hex="0x" + bytes(alice.public_key).hex(),
        signer="0x" + bytes(alice.public_key).hex(),
        time_ms=1_700_000_000_000,
        data=b"[/nope] [red]lit[/red]\n\x1b[31mraw\x1b[0m",
        space_id="0x" + "cc" * 32,
        channel_id=2,
    )

    async def read_tricky(self, space, **kw):
        return MessagePage(messages=[tricky], next_cursor=None, truncated=False)

    monkeypatch.setattr(FakeMessaging, "read_public", read_tricky)
    res = runner.invoke(app, ["msg", "read", "--netuid", "1", "--all-channels"])
    assert res.exit_code == 0, res.output
    assert "┏" not in res.output and "┃" not in res.output
    assert "[/nope] [red]lit[/red]" in res.output
    assert "\x1b" not in res.output
    assert "#2" in res.output

    res = runner.invoke(app, ["msg", "spaces"])
    assert res.exit_code == 0, res.output
    assert "┏" not in res.output and "general" in res.output
