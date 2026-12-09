"""Interrupted protected setup resumes without duplicate grants or migration fees."""

from __future__ import annotations

import asyncio
import json
from copy import deepcopy
from hashlib import blake2b
from types import SimpleNamespace

import pytest
import typer

from bittensor import Balance
from bittensor import config as cfg
from bittensor import protected_account as pa
from bittensor import proxy_announcements as ann
from bittensor.cli import prompt
from bittensor.cli import protected as protected_cli
from bittensor.cli.context import AppContext
from bittensor.intents import AnnounceProxyCall, CreatePureProxy, SwapColdkey, Transfer
from bittensor.sp_core import Keypair

GENESIS = "0x" + "e1" * 32
EXISTENTIAL_DEPOSIT = 500
KEY_SWAP_COST = 10**8
SWAP_FEE = 628_138_775
PURE_PROXY_BASE = 100_000
PURE_PROXY_FACTOR = 20_000
PURE_PROXY_FEE = 60_000
ANNOUNCE_BASE = 36_000
ANNOUNCE_FACTOR = 68_000
ANNOUNCE_FEE = 40_000


class _SetupChain:
    def __init__(self, controller):
        self.controller = controller
        self.pure = pa.derive_legacy_pure_ss58(
            controller, height=100, ext_index=0, proxy_type="Any", index=0
        )
        self.grants = []
        self.announcements = []
        self.announcement_deposit = 0
        self.payloads = {}
        self.submitted = []
        self.fail_allow = None
        self.lose_allow_receipt = None
        self.fail_swap = False
        self.lose_swap_receipt = False
        self.fail_render = None
        self.swap_approval_only = False
        self.pending_multisig = False
        self.fail_multisig_read = False
        self.decline_swap = False
        self.legacy_announcement = None
        self.fail_second_round = False
        self.free = 10**12
        self.current_block = 100
        self.finalized_block = None
        self.block_events: dict[int, list[dict]] = {
            100: [
                {
                    "extrinsic_idx": 0,
                    "event": {
                        "module_id": "Proxy",
                        "event_id": "PureCreated",
                        "attributes": {"pure": self.pure, "who": self.controller},
                    },
                }
            ]
        }
        self.unreadable_blocks: set[int] = set()
        self._substrate = self

    async def block_hash(self, block=0):
        if block == 0:
            return GENESIS
        if block in self.unreadable_blocks:
            return None
        return f"0x{int(block):064x}"

    async def block(self):
        return self.current_block

    async def finalized_block_number(self):
        return self.current_block if self.finalized_block is None else self.finalized_block

    async def spec_version(self):
        return 500

    async def compose(self, call):
        return call

    async def estimate_fee(self, call, public):
        assert public.ss58_address == self.controller
        pallet, function = tuple(call)[:2]
        if (pallet, function) == ("Proxy", "create_pure"):
            return Balance.from_rao(PURE_PROXY_FEE)
        if (pallet, function) == ("Proxy", "announce"):
            return Balance.from_rao(ANNOUNCE_FEE)
        assert (pallet, function) == ("SubtensorModule", "swap_coldkey")
        return Balance.from_rao(SWAP_FEE)

    async def events(self, block_hash):
        height = int(str(block_hash), 16)
        if height in self.unreadable_blocks:
            raise OSError(f"block {height} unavailable")
        return deepcopy(self.block_events.get(height, []))

    async def read(self, name, **_kwargs):
        if name == "proxies":
            return {"proxies": deepcopy(self.grants)}
        if name == "proxy_announcements":
            return {"announcements": deepcopy(self.announcements)}
        if name == "coldkey_swap_announcement":
            return deepcopy(self.legacy_announcement)
        if name == "multisig":
            assert _kwargs == {"account_ss58": self.controller, "call_hash": "0x" + "e3" * 32}
            if self.fail_multisig_read:
                raise OSError("multisig RPC unavailable")
            return {"timepoint": {"height": 100, "index": 0}} if self.pending_multisig else None
        raise AssertionError(f"unexpected read {name}")

    async def query(self, item, params=None):
        assert params == [self.controller]
        if (item[0], item[1]) == ("System", "Account"):
            return {"data": {"free": self.free}}
        if (item[0], item[1]) == ("Proxy", "Announcements"):
            return (deepcopy(self.announcements), self.announcement_deposit)
        assert (item[0], item[1]) in (
            ("SubtensorModule", "StakingHotkeys"),
            ("SubtensorModule", "OwnedHotkeys"),
        )
        return []

    async def at(self, block=None):
        return self

    async def constant(self, item, name=None):
        key = tuple(item)[:2] if name is None else (item, name)
        return {
            ("SubtensorModule", "KeySwapCost"): KEY_SWAP_COST,
            ("Balances", "ExistentialDeposit"): EXISTENTIAL_DEPOSIT,
            ("HashedAccounts", "MlDsaRegistrationDeposit"): None,
            ("Proxy", "ProxyDepositBase"): PURE_PROXY_BASE,
            ("Proxy", "ProxyDepositFactor"): PURE_PROXY_FACTOR,
            ("Proxy", "AnnouncementDepositBase"): ANNOUNCE_BASE,
            ("Proxy", "AnnouncementDepositFactor"): ANNOUNCE_FACTOR,
        }[key]

    def swap_coldkey(self, *, old=None, new=None, block=None, failed=False):
        # The pure proxy's reserved deposit keeps the controller alive.
        self.pending_multisig = False
        self.free = EXISTENTIAL_DEPOSIT
        height = self.current_block if block is None else block
        self.current_block = max(self.current_block, height)
        events = [
            {
                "extrinsic_idx": 1,
                "event": {
                    "module_id": "SubtensorModule",
                    "event_id": "ColdkeySwapped",
                    "attributes": {
                        "old_coldkey": old or self.controller,
                        "new_coldkey": new or self.pure,
                    },
                },
            }
        ]
        if failed:
            events.append(
                {
                    "extrinsic_idx": 1,
                    "event": {
                        "module_id": "System",
                        "event_id": "ExtrinsicFailed",
                        "attributes": {},
                    },
                }
            )
        self.block_events.setdefault(height, []).extend(events)
        return events

    def submit(self, intent, **kwargs):
        if isinstance(intent, SwapColdkey) and self.decline_swap:
            self.decline_swap = False
            raise typer.Exit(1)
        if kwargs.get("before_submit"):
            kwargs["before_submit"]()
        result = self._submit(intent, **kwargs)
        if isinstance(intent, SwapColdkey) and self.fail_second_round:
            # A second multisig signatory's round fails on chain, or reaches the
            # threshold and the swap itself fails.
            executed = self.fail_second_round == "executed"
            self.fail_second_round = False
            self.pending_multisig = not executed
            events = [_event("Multisig", "MultisigExecuted", {})] if executed else []
            kwargs["before_submit"]()
            kwargs["on_result"](
                SimpleNamespace(success=False, events=events, data={}, extrinsic_id=None)
            )
            raise typer.Exit(1)
        return result

    def _submit(self, intent, **kwargs):
        data = {}
        events = []
        if isinstance(intent, CreatePureProxy):
            self.grants.append(
                {"delegate": self.controller, "proxy_type": "Any", "delay": intent.delay}
            )
            data = {
                "pure_proxy": self.pure,
                "spawner": self.controller,
                "height": 100,
                "ext_index": 0,
            }
        elif isinstance(intent, AnnounceProxyCall):
            payload = self.payloads[intent.call_hash]
            if self.fail_allow is not None and self.fail_allow == payload.get("proxy_type"):
                self.fail_allow = None
                return SimpleNamespace(success=False, events=[], data={}, extrinsic_id=None)
            self.announcements.append(
                {"real": self.pure, "call_hash": intent.call_hash, "height": 100}
            )
            new_deposit = ANNOUNCE_BASE + ANNOUNCE_FACTOR * len(self.announcements)
            self.announcement_deposit = max(self.announcement_deposit, new_deposit)
            if self.lose_allow_receipt is not None and self.lose_allow_receipt == payload.get(
                "proxy_type"
            ):
                self.lose_allow_receipt = None
                self.submitted.append(intent)
                raise OSError("allow receipt interrupted")
        elif isinstance(intent, SwapColdkey):
            if self.fail_swap:
                self.fail_swap = False
                result = SimpleNamespace(success=False, events=[], data={}, extrinsic_id=None)
                if kwargs.get("on_result"):
                    kwargs["on_result"](result)
                return result
            if self.swap_approval_only:
                self.pending_multisig = True
                events = [
                    {
                        "event": {
                            "module_id": "Multisig",
                            "event_id": "NewMultisig",
                            "attributes": {
                                "multisig": self.controller,
                                "call_hash": "0x" + "e3" * 32,
                            },
                        }
                    }
                ]
            else:
                events = self.swap_coldkey()
                if self.lose_swap_receipt == "unknown":
                    # The connection drops after broadcast.
                    self.lose_swap_receipt = False
                    self.submitted.append(intent)
                    result = SimpleNamespace(
                        success=False,
                        events=[],
                        data={"submission_outcome_unknown": True},
                        extrinsic_id=None,
                    )
                    kwargs["on_result"](result)
                    return result
                if self.lose_swap_receipt:
                    self.lose_swap_receipt = False
                    self.submitted.append(intent)
                    raise OSError("migration receipt interrupted")
        else:
            raise AssertionError(f"unexpected submit {intent.op}")
        self.submitted.append(intent)
        result = SimpleNamespace(success=True, events=events, data=data, extrinsic_id="100-0")
        if kwargs.get("on_result"):
            kwargs["on_result"](result)
        if self.fail_render == intent.op:
            self.fail_render = None
            raise OSError("receipt rendering interrupted")
        return result


@pytest.fixture
def setup_context(tmp_path, monkeypatch):
    monkeypatch.setenv("BTCLI_PROTECTED_PATH", str(tmp_path / "protected.json"))
    monkeypatch.setenv("BTCLI_PROXY_ANNOUNCEMENTS_PATH", str(tmp_path / "announcements.json"))
    monkeypatch.setenv("BTCLI_PROXIES_PATH", str(tmp_path / "proxies.json"))
    public = Keypair.create_from_seed(bytes([111]) * 32, 1)
    controller = public.ss58_address
    chain = _SetupChain(controller)
    output = SimpleNamespace(messages=[], errors=[], json_mode=True)
    output.message = output.messages.append
    output.error = lambda message, **_kw: output.errors.append(message)
    ctx = AppContext(
        network="test",
        wallet_name="owner",
        hotkey_name=None,
        wallet_path=None,
        assume_yes=True,
        dry_run=False,
        output=output,
    )
    monkeypatch.setattr(ctx, "run", lambda fn: asyncio.run(fn(chain)))
    monkeypatch.setattr(ctx, "wallet", lambda: SimpleNamespace(coldkeypub=public))
    monkeypatch.setattr(ctx, "resolve_address", lambda _param, value: value or controller)
    monkeypatch.setattr(ctx, "submit", chain.submit)
    monkeypatch.setattr(prompt, "confirm_wallet", lambda *_a, **_kw: "owner")

    async def compose(_substrate, intent, _real, _wallet):
        payload = json.dumps(intent.to_dict(), sort_keys=True).encode()
        digest = blake2b(payload, digest_size=32).digest()
        call_hash = "0x" + digest.hex()
        chain.payloads[call_hash] = intent.to_dict()
        return SimpleNamespace(data=payload, call_hash=digest), call_hash, {}

    monkeypatch.setattr(protected_cli, "compose_announceable_call", compose)
    return ctx, chain


def _event(module_id, event_id, attributes):
    return {"event": {"module_id": module_id, "event_id": event_id, "attributes": attributes}}


def _swapped(old, new):
    return [_event("SubtensorModule", "ColdkeySwapped", {"old_coldkey": old, "new_coldkey": new})]


def _protect(ctx, *, allow=(), delay=None):
    protected_cli.run_protect(ctx, delay_raw=delay, allow=list(allow), disallow=[], allow_key=None)


def _record():
    return pa.get_by_controller("owner", genesis_hash=GENESIS)


def _submitted(chain, op):
    return [intent for intent in chain.submitted if intent.op == op]


# PR #3305: changing an allow must never silently shorten a seven-day protection window.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_omitted_delay_preserves_live_seven_day_window(setup_context):
    ctx, chain = setup_context
    _protect(ctx, delay="7d")
    delay = pa.parse_delay_to_blocks("7d")
    assert chain.grants[0]["delay"] == delay
    # The cached value may be stale; the currently active grant is authoritative.
    pa.upsert_protected({**_record(), "delay_blocks": 36})
    _protect(ctx, allow=["weights"])
    queued = ann.list_for_wallet("owner", genesis_hash=GENESIS)
    assert [row["category"] for row in queued] == ["allow:Weights"]
    assert queued[0]["delay_blocks"] == delay
    assert _record()["delay_blocks"] == delay


# PR #3305: interrupted setup must not enable routing or abandon the requested asset migration.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.parametrize(
    "failure",
    [
        "allow",
        "allow_receipt",
        "swap",
        "swap_receipt",
        "book",
        "create_render",
        "swap_render",
    ],
)
def test_setup_resumes_missing_steps_without_duplicate_chain_calls(
    setup_context, monkeypatch, failure
):
    ctx, chain = setup_context
    if failure == "allow":
        chain.fail_allow = "Staking"
    elif failure == "allow_receipt":
        chain.lose_allow_receipt = "Staking"
    elif failure == "swap":
        chain.fail_swap = True
    elif failure == "swap_receipt":
        chain.lose_swap_receipt = True
    elif failure == "create_render":
        chain.fail_render = "create_pure_proxy"
    elif failure == "swap_render":
        chain.fail_render = "swap_coldkey"
    else:
        original_add = cfg.add_proxy

        def fail_book_once(entry):
            monkeypatch.setattr(cfg, "add_proxy", original_add)
            raise OSError("book write interrupted")

        monkeypatch.setattr(cfg, "add_proxy", fail_book_once)
    with pytest.raises((typer.Exit, OSError)):
        _protect(ctx, allow=["weights", "staking"], delay="7d")
    interrupted = _record()
    assert interrupted is not None
    assert pa.protected_setup_pending(interrupted)
    with pytest.raises(typer.Exit):
        protected_cli.maybe_route_protected(
            ctx,
            Transfer(dest_ss58=chain.controller, amount_tao=1),
            proxy_for=None,
            user_set_proxy=False,
        )

    # Retry without restating the original options; saved intent and live facts
    # must recover both desired grants and the coldkey migration.
    _protect(ctx)
    assert len(_submitted(chain, "create_pure_proxy")) == 1
    assert len(_submitted(chain, "announce_proxy_call")) == 2
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert len(chain.announcements) == 2
    assert not pa.protected_setup_pending(_record())
    assert _record()["pending_allows"] == ["Weights", "Staking"]
    assert _record()["coldkey_swap"]["status"] == "swapped"
    assert _record()["delay_blocks"] == pa.parse_delay_to_blocks("7d")


@pytest.mark.parametrize("outcome", ["declined", "failed"])
def test_swap_that_moved_nothing_stays_owed(setup_context, outcome):
    ctx, chain = setup_context
    if outcome == "declined":
        chain.decline_swap = True
    else:
        chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert _record()["coldkey_swap"] == {"status": "pending"}


def test_swap_with_unknown_outcome_is_not_resubmitted(setup_context):
    ctx, chain = setup_context
    chain.lose_swap_receipt = "unknown"
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert _record()["coldkey_swap"]["status"] == "submitted"
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record()["coldkey_swap"]["status"] == "swapped"


def test_pending_multisig_migration_waits_on_an_emptied_controller(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.free = EXISTENTIAL_DEPOSIT
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record()["coldkey_swap"]["status"] == "awaiting_approval"
    assert pa.protected_setup_pending(_record())


def test_setup_reuses_book_pure_and_its_original_delay(setup_context):
    ctx, chain = setup_context
    delay = pa.parse_delay_to_blocks("7d")
    chain.grants = [{"delegate": chain.controller, "proxy_type": "Any", "delay": delay}]
    cfg.add_proxy(
        {
            "name": pa.default_protected_name("owner"),
            "address": chain.pure,
            "genesis_hash": GENESIS,
            "spawner": chain.controller,
            "height": 100,
            "ext_index": 0,
            "proxy_type": "Any",
            "delay": delay,
            "index": 0,
        }
    )
    _protect(ctx)
    assert not _submitted(chain, "create_pure_proxy")
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record()["delay_blocks"] == delay
    assert not pa.protected_setup_pending(_record())


def test_setup_waits_for_multisig_migration_without_duplicate_approval(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    assert pa.protected_setup_pending(_record())
    assert _record()["coldkey_swap"]["status"] == "awaiting_approval"
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert pa.protected_setup_pending(_record())
    chain.swap_coldkey()
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert not pa.protected_setup_pending(_record())


def test_cancelled_multisig_migration_can_be_retried(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    assert _record()["coldkey_swap"]["multisig_announcement"] == {
        "account_ss58": chain.controller,
        "call_hash": "0x" + "e3" * 32,
    }
    chain.pending_multisig = False
    chain.swap_approval_only = False
    _protect(ctx)
    assert len(_submitted(chain, "create_pure_proxy")) == 1
    assert len(_submitted(chain, "swap_coldkey")) == 2
    assert not pa.protected_setup_pending(_record())


def test_cancelled_multisig_migration_needs_a_controller_that_can_pay(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.pending_multisig = False
    chain.free = EXISTENTIAL_DEPOSIT + KEY_SWAP_COST - 1
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert ctx.output.errors[-1] == "the controller cannot pay the coldkey swap cost"
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record()["coldkey_swap"] == {"status": "pending"}


def test_unreadable_multisig_migration_stays_pending_without_resubmission(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.fail_multisig_read = True
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert pa.protected_setup_pending(_record())
    assert "approval state is unknown" in ctx.output.messages[-1]


def test_setup_recognizes_allow_executed_before_retry(setup_context):
    ctx, chain = setup_context
    chain.fail_allow = "Staking"
    with pytest.raises(typer.Exit):
        _protect(ctx, allow=["weights", "staking"])
    chain.grants.append({"delegate": chain.controller, "proxy_type": "Weights", "delay": 0})
    chain.announcements.clear()
    _protect(ctx)
    assert len(_submitted(chain, "announce_proxy_call")) == 2
    assert _record()["allows"] == ["Weights"]
    assert _record()["pending_allows"] == ["Staking"]
    assert not pa.protected_setup_pending(_record())


@pytest.mark.parametrize("existing", [False, True])
def test_setup_dry_run_does_not_write_or_submit(setup_context, existing):
    ctx, chain = setup_context
    if existing:
        chain.fail_swap = True
        with pytest.raises(typer.Exit):
            _protect(ctx, allow=["weights"])
    before = (
        pa.load_protected(),
        cfg.load_proxies(),
        ann.load_announcements(),
        list(chain.submitted),
    )
    ctx.dry_run = True
    _protect(ctx, allow=["staking"])
    assert (
        pa.load_protected(),
        cfg.load_proxies(),
        ann.load_announcements(),
        chain.submitted,
    ) == before
    assert "Dry run:" in ctx.output.messages[-1]


def test_failed_later_multisig_round_keeps_the_open_approval(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    chain.fail_second_round = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert _record()["coldkey_swap"]["status"] == "awaiting_approval"
    assert _record()["coldkey_swap"]["multisig_announcement"]["call_hash"] == "0x" + "e3" * 32
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert "waiting for approval" in ctx.output.messages[-1]


def test_cancelled_multisig_migration_whose_retry_fails_stays_owed(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.pending_multisig = False
    chain.swap_approval_only = False
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert _record()["coldkey_swap"] == {"status": "pending"}


@pytest.mark.parametrize("executed", [False, True])
def test_setup_resumes_an_interrupted_announced_swap(setup_context, executed):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    # Saved by a setup interrupted after announcing, before swaps became immediate.
    pa.upsert_protected(
        {**_record(), "coldkey_swap": {"status": "announced", "new_coldkey_ss58": chain.pure}}
    )
    if executed:
        chain.swap_coldkey()
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == (0 if executed else 1)
    assert _record()["coldkey_swap"]["status"] == "swapped"
    assert not pa.protected_setup_pending(_record())


def test_open_legacy_announcement_is_finished_as_announced(setup_context):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    pa.upsert_protected(
        {**_record(), "coldkey_swap": {"status": "announced", "new_coldkey_ss58": chain.pure}}
    )
    chain.legacy_announcement = {"execute_block": 200, "new_coldkey_hash": "0x" + "e4" * 32}
    chain.free = EXISTENTIAL_DEPOSIT
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert (
        ctx.output.errors[-1]
        == "the controller still has a coldkey swap announcement, dispute or recovery lock"
    )
    assert not _submitted(chain, "swap_coldkey")
    assert _record()["coldkey_swap"]["status"] == "announced"


def test_open_announcement_blocks_a_setup_still_awaiting_approval(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    assert _record()["coldkey_swap"]["status"] == "awaiting_approval"
    chain.legacy_announcement = {"execute_block": 200, "new_coldkey_hash": "0x" + "e4" * 32}
    chain.free = EXISTENTIAL_DEPOSIT
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert (
        ctx.output.errors[-1]
        == "the controller still has a coldkey swap announcement, dispute or recovery lock"
    )
    assert _record()["coldkey_swap"]["status"] == "awaiting_approval"
    assert len(_submitted(chain, "swap_coldkey")) == 1


def test_hand_run_swap_into_the_pure_settles_a_paused_setup(setup_context):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    # `btcli wallet swap-coldkey --new-coldkey <pure>`, then the controller is topped up.
    chain.swap_coldkey()
    protected_cli.offer_post_migration_funding(
        ctx, _swapped(chain.controller, chain.pure), controller_wallet="owner"
    )
    chain.free = 10**12
    _protect(ctx)
    assert not _submitted(chain, "swap_coldkey")
    assert _record()["coldkey_swap"]["status"] == "swapped"
    assert not pa.protected_setup_pending(_record())


def test_controller_funding_waits_only_for_the_migration(setup_context, monkeypatch):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    monkeypatch.setattr(protected_cli, "_live_controller_delay", lambda *_a, **_k: None)
    monkeypatch.setattr(
        protected_cli, "_controller_funding", lambda *_a: {"top_up_rao": 0, "low": False}
    )
    with pytest.raises(typer.Exit):
        protected_cli.run_fund(ctx, from_wallet="reserve")
    chain.swap_coldkey()
    protected_cli.offer_post_migration_funding(
        ctx, _swapped(chain.controller, chain.pure), controller_wallet="owner"
    )
    assert pa.protected_setup_pending(_record())
    protected_cli.run_fund(ctx, from_wallet="reserve")
    assert ctx.output.messages[-1] == "Controller already has the recommended funding."


@pytest.mark.parametrize("free", [EXISTENTIAL_DEPOSIT, EXISTENTIAL_DEPOSIT + KEY_SWAP_COST - 1])
def test_unfunded_controller_is_not_mistaken_for_a_migrated_one(setup_context, free):
    ctx, chain = setup_context
    chain.free = free
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert ctx.output.errors[-1] == "the controller cannot pay the coldkey swap cost"
    assert not _submitted(chain, "swap_coldkey")
    assert not _submitted(chain, "create_pure_proxy")
    assert _record() is None


@pytest.mark.parametrize("status", ["announced", "submitted"])
def test_unfunded_controller_is_not_sent_a_swap_it_still_owes(setup_context, status):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    pa.upsert_protected(
        {**_record(), "coldkey_swap": {"status": status, "new_coldkey_ss58": chain.pure}}
    )
    chain.free = EXISTENTIAL_DEPOSIT + KEY_SWAP_COST - 1
    swaps = len(_submitted(chain, "swap_coldkey"))
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert ctx.output.errors[-1] == "the controller cannot pay the coldkey swap cost"
    assert len(_submitted(chain, "swap_coldkey")) == swaps


def test_controller_funding_waits_for_a_legacy_announced_swap(setup_context, monkeypatch):
    ctx, chain = setup_context
    _protect(ctx)
    assert not pa.protected_setup_pending(_record())
    monkeypatch.setattr(protected_cli, "_live_controller_delay", lambda *_a, **_k: None)
    monkeypatch.setattr(
        protected_cli, "_controller_funding", lambda *_a: {"top_up_rao": 1, "low": True}
    )
    chain.legacy_announcement = {"execute_block": 200, "new_coldkey_hash": "0x" + "e4" * 32}
    with pytest.raises(typer.Exit):
        protected_cli.run_fund(ctx, from_wallet="reserve")
    assert ctx.output.errors[-1] == (
        "complete the coldkey migration before topping up its controller"
    )


@pytest.mark.parametrize("swap", ["approval", "another account"])
def test_only_the_controllers_own_swap_settles_a_paused_setup(setup_context, swap):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    other = Keypair.create_from_seed(bytes([112]) * 32, 1).ss58_address
    events = (
        [_event("Multisig", "NewMultisig", {})]
        if swap == "approval"
        else _swapped(other, chain.pure)
    )
    protected_cli.offer_post_migration_funding(ctx, events, controller_wallet="owner")
    assert _record()["coldkey_swap"] == {"status": "pending"}


def test_multisig_migration_whose_swap_failed_on_execution_is_owed_again(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    chain.fail_second_round = "executed"
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert _record()["coldkey_swap"] == {"status": "pending"}


@pytest.mark.parametrize("status", ["announced", "submitted", "awaiting_approval"])
def test_low_balance_without_coldkey_swapped_event_does_not_mark_migration_complete(
    setup_context, status
):
    ctx, chain = setup_context
    if status == "awaiting_approval":
        chain.swap_approval_only = True
        _protect(ctx)
        chain.pending_multisig = False
    else:
        chain.fail_swap = True
        with pytest.raises(typer.Exit):
            _protect(ctx)
        pa.upsert_protected(
            {**_record(), "coldkey_swap": {"status": status, "new_coldkey_ss58": chain.pure}}
        )
    # Controller holds only ED (for example after clearing a legacy announcement while
    # still holding Gamma), with no ColdkeySwapped event on chain.
    chain.free = EXISTENTIAL_DEPOSIT
    swaps_before = len(_submitted(chain, "swap_coldkey"))
    with pytest.raises(typer.Exit) as err:
        _protect(ctx)
    assert err.value.exit_code == 2
    assert ctx.output.errors[-1] == "the controller cannot pay the coldkey swap cost"
    assert len(_submitted(chain, "swap_coldkey")) == swaps_before
    assert pa.protected_setup_pending(_record())
    assert _record()["coldkey_swap"]["status"] != "swapped"


@pytest.mark.parametrize("mismatch", ["wrong_source", "wrong_dest", "failed_extrinsic"])
def test_mismatched_or_failed_coldkey_swapped_event_does_not_settle_migration(
    setup_context, mismatch
):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    pa.upsert_protected(
        {**_record(), "coldkey_swap": {"status": "announced", "new_coldkey_ss58": chain.pure}}
    )
    other = Keypair.create_from_seed(bytes([112]) * 32, 1).ss58_address
    if mismatch == "wrong_source":
        chain.swap_coldkey(old=other, new=chain.pure, block=101)
    elif mismatch == "wrong_dest":
        chain.swap_coldkey(old=chain.controller, new=other, block=101)
    else:
        chain.swap_coldkey(old=chain.controller, new=chain.pure, block=101, failed=True)
    with pytest.raises(typer.Exit) as err:
        _protect(ctx)
    assert err.value.exit_code == 2
    assert ctx.output.errors[-1] == "the controller cannot pay the coldkey swap cost"
    assert pa.protected_setup_pending(_record())
    assert _record()["coldkey_swap"]["status"] == "announced"


def test_matching_coldkey_swapped_event_in_later_block_settles_even_after_top_up(setup_context):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.swap_coldkey(block=103)
    chain.current_block = 105
    # Controller was already topped up after the swap landed.
    chain.free = 10**12
    _protect(ctx)
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record()["coldkey_swap"]["status"] == "swapped"
    assert not pa.protected_setup_pending(_record())


def test_unreadable_block_history_fails_closed_without_marking_swapped_or_resubmitting(
    setup_context,
):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    pa.upsert_protected(
        {**_record(), "coldkey_swap": {"status": "submitted", "new_coldkey_ss58": chain.pure}}
    )
    chain.current_block = 103
    chain.unreadable_blocks.add(102)
    with pytest.raises(typer.Exit) as err:
        _protect(ctx)
    assert err.value.exit_code == 2
    assert "cannot verify whether the coldkey migration completed" in ctx.output.errors[-1]
    assert not _submitted(chain, "swap_coldkey")
    assert pa.protected_setup_pending(_record())
    assert _record()["coldkey_swap"]["status"] == "submitted"


# A lost coldkey swap receipt must not permanently block protected-account setup.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_resume_uses_a_finalized_swap_block_outside_the_scan_window(setup_context, monkeypatch):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.swap_coldkey(block=103)
    chain.current_block = 2_000
    monkeypatch.setattr(chain, "finalized_block_number", chain.block, raising=False)

    protected_cli.run_protect(
        ctx, delay_raw=None, allow=[], disallow=[], allow_key=None, swap_block=103
    )

    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record()["coldkey_swap"]["status"] == "swapped"
    assert not pa.protected_setup_pending(_record())


@pytest.mark.parametrize(
    ("block", "error"),
    [
        (99, "the supplied block must be at or after the start of this setup's swap"),
        (103, "block 103 has no successful ColdkeySwapped for this setup"),
        (2_001, "block 2001 is not finalized"),
    ],
)
def test_resume_rejects_unverified_swap_block(setup_context, monkeypatch, block, error):
    ctx, chain = setup_context
    chain.swap_approval_only = True
    _protect(ctx)
    chain.current_block = 2_000
    monkeypatch.setattr(chain, "finalized_block_number", chain.block, raising=False)
    before = _record()

    with pytest.raises(typer.Exit) as exc:
        protected_cli.run_protect(
            ctx, delay_raw=None, allow=[], disallow=[], allow_key=None, swap_block=block
        )

    assert exc.value.exit_code == 2
    assert ctx.output.errors[-1] == error
    assert len(_submitted(chain, "swap_coldkey")) == 1
    assert _record() == before


def test_protect_rejects_pre_v500_before_creating_a_pure_proxy(setup_context, monkeypatch):
    ctx, chain = setup_context

    async def spec_version():
        return 498

    monkeypatch.setattr(chain, "spec_version", spec_version)
    with pytest.raises(typer.Exit) as exc:
        _protect(ctx)

    assert exc.value.exit_code == 2
    assert "require runtime v500" in ctx.output.errors[-1]
    assert not chain.submitted
    assert not pa.load_protected()


def test_upfront_swap_fee_is_checked_before_creating_pure_proxy(setup_context):
    ctx, chain = setup_context
    chain.free = EXISTENTIAL_DEPOSIT + KEY_SWAP_COST + SWAP_FEE - 1
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert "upfront fee" in ctx.output.errors[-1]
    assert not chain.submitted
    assert _record() is None


@pytest.mark.parametrize("balance_offset", [-1, 0])
def test_initial_budget_includes_pure_proxy_fee_and_reserve(setup_context, balance_offset):
    ctx, chain = setup_context
    chain.free = (
        EXISTENTIAL_DEPOSIT
        + KEY_SWAP_COST
        + SWAP_FEE
        + PURE_PROXY_BASE
        + PURE_PROXY_FACTOR
        + PURE_PROXY_FEE
        + balance_offset
    )
    if balance_offset < 0:
        with pytest.raises(typer.Exit):
            _protect(ctx)
        assert "pure proxy creation and the coldkey swap" in ctx.output.errors[-1]
        assert not chain.submitted
    else:
        _protect(ctx)
        assert len(_submitted(chain, "create_pure_proxy")) == 1
        assert len(_submitted(chain, "swap_coldkey")) == 1


@pytest.mark.parametrize("shortfall", [ANNOUNCE_BASE + ANNOUNCE_FACTOR + ANNOUNCE_FEE, 1, 0])
def test_initial_budget_includes_allow_announcement_fee_and_reserve(setup_context, shortfall):
    ctx, chain = setup_context
    chain.free = (
        EXISTENTIAL_DEPOSIT
        + KEY_SWAP_COST
        + SWAP_FEE
        + PURE_PROXY_BASE
        + PURE_PROXY_FACTOR
        + PURE_PROXY_FEE
        + ANNOUNCE_BASE
        + ANNOUNCE_FACTOR
        + ANNOUNCE_FEE
        - shortfall
    )
    if shortfall > 0:
        with pytest.raises(typer.Exit):
            _protect(ctx, allow=["weights"])
        assert "allow announcements" in ctx.output.errors[-1]
        assert not chain.submitted
    else:
        _protect(ctx, allow=["weights"])
        assert len(_submitted(chain, "create_pure_proxy")) == 1
        assert len(_submitted(chain, "announce_proxy_call")) == 1
        assert len(_submitted(chain, "swap_coldkey")) == 1


@pytest.mark.parametrize("status", ["pending", "submitted"])
def test_protect_waits_for_a_matching_swap_to_finalize(setup_context, status):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    record = _record()
    pa.upsert_protected({**record, "coldkey_swap": {"status": status}})
    chain.swap_coldkey(block=102)
    chain.finalized_block = 101
    chain.free = 10**12
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert pa.protected_setup_pending(_record())
    assert not _submitted(chain, "swap_coldkey")
    chain.finalized_block = 102
    _protect(ctx)
    assert not pa.protected_setup_pending(_record())
    assert not _submitted(chain, "swap_coldkey")


def test_protect_keeps_a_missing_receipt_pending_while_its_signature_can_land(setup_context):
    ctx, chain = setup_context
    chain.fail_swap = True
    with pytest.raises(typer.Exit):
        _protect(ctx)
    record = _record()
    pa.upsert_protected(
        {**record, "coldkey_swap": {"status": "submitted", "submitted_at_block": 100}}
    )
    chain.current_block = 101
    with pytest.raises(typer.Exit):
        _protect(ctx)
    assert _record()["coldkey_swap"]["status"] == "submitted"
    assert not _submitted(chain, "swap_coldkey")
