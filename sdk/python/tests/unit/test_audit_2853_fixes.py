"""Regression tests covering the PR #2853 audit fixes in the Python SDK."""

from __future__ import annotations

from types import SimpleNamespace

import pytest

from bittensor import error_map, hyperparams
from bittensor.cli import protected
from bittensor.error_map import ErrorCode
from bittensor.intents import (
    AddStake,
    ExecuteProxyAnnounced,
    OpenBuyLong,
    OpenLong,
    SpendGamma,
    Transfer,
)
from bittensor.intents._money import UNBOUNDED
from bittensor.intents.plan import Policy
from bittensor.metagraph import _decode_fields
from bittensor.protected_funding import funding_budget
from bittensor.reads import base as reads_base
from bittensor.reads import epochs as epochs_reads
from bittensor.reads import identity as identity_reads
from bittensor.settings import GLOBAL_MAX_SUBNET_COUNT
from tests.harness.samples import ALICE, BOB, BOB_HOT


def test_open_long_open_buy_long_and_spend_gamma_respect_spend_caps():
    intents = [
        OpenLong(netuid=1, hotkey_ss58=BOB_HOT, tao="1"),
        OpenBuyLong(netuid=1, hotkey_ss58=BOB_HOT, alpha="1"),
        SpendGamma(netuid=1, service_hotkey_ss58=BOB_HOT, amount_gamma="1"),
    ]
    policy = Policy(max_spend_tao=0)
    for intent in intents:
        assert intent.spend() is UNBOUNDED
        assert policy.check(intent, fee=None), f"{intent.op} must be rejected by max_spend_tao=0"


def test_big_raw_commitment_fields_decode_utf8_and_binary():
    long_text = "a" * 200
    assert _decode_fields([{"BigRaw": long_text}]) == long_text
    assert identity_reads._decode_commitment_data([{"BigRaw": long_text}]) == long_text

    prefixed = "0x" + "61" * 100
    escaped_hex = "0x" + prefixed.encode("utf-8").hex()
    assert _decode_fields([{"BigRaw": escaped_hex}]) == prefixed
    assert identity_reads._decode_commitment_data([{"BigRaw": escaped_hex}]) == prefixed

    binary = "0x" + "fffe" * 80
    assert _decode_fields([{"BigRaw": binary}]) == binary
    assert identity_reads._decode_commitment_data([{"BigRaw": binary}]) == binary


def test_hyperparameter_to_raw_normalizes_whitespace_case_and_plus():
    assert hyperparams.to_raw("registration_allowed", "True") == 1
    assert hyperparams.to_raw("registration_allowed", " true ") == 1
    assert hyperparams.to_raw("registration_allowed", "FALSE") == 0
    assert hyperparams.to_raw("registration_allowed", "+1") == 1
    assert hyperparams.to_raw("registration_allowed", " +0 ") == 0
    assert hyperparams.to_raw("tempo", "+360") == 360
    assert hyperparams.to_raw("tempo", " 720 ") == 720


async def test_channel_commitment_unwraps_0x_literal_and_utf8_text_handles_non_hex():
    assert reads_base.utf8_text("0xnothex") == "0xnothex"

    class FakeView:
        async def runtime(self, _item, _params):
            return {"block": 10, "deposit": 0, "info": {"fields": []}}

        async def query(self, item, _params):
            if item[1] == "ChannelRevealedCommitments":
                return [
                    ("0x" + b"0x6869".hex(), 12),
                    ("0xfffe", 13),
                    ("plain-text", 14),
                ]
            return None

    res = await identity_reads.channel_commitment(
        FakeView(), netuid=1, mechid=0, channel=0, hotkey_ss58=BOB_HOT
    )
    assert res is not None
    assert res.revealed == [
        {"data": "0x6869", "block": 12},
        {"data": "0xfffe", "block": 13},
        {"data": "plain-text", "block": 14},
    ]


async def test_generic_commitments_read_forwards_revealed_encoding(monkeypatch):
    seen = {}

    async def fake_fetch(view, netuid, *, revealed_encoding="raw"):
        seen["netuid"] = netuid
        seen["revealed_encoding"] = revealed_encoding
        return {}

    monkeypatch.setattr(identity_reads.metagraph_module, "fetch_commitments", fake_fetch)
    assert await identity_reads.commitments(object(), netuid=3, revealed_encoding="scale") == []
    assert seen == {"netuid": 3, "revealed_encoding": "scale"}


def test_error_map_includes_evm_pq_and_ec_freeze_codes():
    assert error_map.CUSTOM_TRANSACTION_ERRORS[220] == "PqAuthorizationRequired"
    assert error_map.CUSTOM_TRANSACTION_ERRORS[221] == "EcFreezeRejected"
    assert error_map.DISPATCH_ERRORS["PqAuthorizationRequired"][0] == ErrorCode.NOT_AUTHORIZED
    assert error_map.DISPATCH_ERRORS["EcFreezeRejected"][0] == ErrorCode.DISABLED


def test_execute_proxy_announced_saved_call_delegates_spend_and_subnet_scope():
    inner = AddStake(netuid=1, hotkey_ss58=BOB_HOT, amount_tao="1")
    args = inner.to_dict()
    op = args.pop("op")
    announced = ExecuteProxyAnnounced(
        delegate_ss58=ALICE,
        real_ss58=BOB,
        inner_op=op,
        inner_args=args,
        announced_call_data="0x01020304",
    )
    assert announced.spend() == inner.spend()
    assert announced.affects_all_subnets() is False
    assert Policy(max_spend_tao=2, allowed_netuids=(1,)).check(announced, fee=None) == []
    assert Policy(max_spend_tao=0.5, allowed_netuids=(1,)).check(announced, fee=None)


@pytest.mark.parametrize(
    "pending_rows,expected_needle",
    [
        (
            [
                {
                    "status": "pending",
                    "plaintext_missing": True,
                    "inner_op": None,
                    "inner_args": {},
                }
            ],
            "cannot be inspected",
        ),
        (
            [
                {
                    "status": "pending",
                    "plaintext_missing": False,
                    "inner_op": "transfer_all",
                    "inner_args": {"dest_ss58": "controller"},
                }
            ],
            "already pending",
        ),
    ],
)
def test_controller_refill_dedupe_blocks_unknown_and_unbounded_pending(
    monkeypatch, pending_rows, expected_needle
):
    messages = []
    ctx = SimpleNamespace(
        assume_yes=True,
        dry_run=False,
        output=SimpleNamespace(message=messages.append),
    )
    state = funding_budget(
        controller="controller",
        account={"data": {"free": 200_000_000, "reserved": 0}},
        announcement_count=0,
        announcement_deposit=0,
        deposit_base=36_000_000,
        deposit_factor=68_000_000,
        existential_deposit=500,
        announce_fee=1000,
        transfer_execution_fee=2000,
        staking_execution_fee=5000,
        fee_payer="controller",
    ).to_dict()
    monkeypatch.setattr(protected, "_controller_funding", lambda *_: state)
    monkeypatch.setattr(protected, "_account_identity", lambda value: value)
    monkeypatch.setattr(protected.ann, "list_for_wallet", lambda *_a, **_k: pending_rows)
    intent = Transfer(dest_ss58=BOB, amount_tao="1")
    result = protected._offer_operation_refill(
        ctx, {"controller_ss58": "controller", "controller_wallet": "owner"}, intent
    )
    assert result is intent
    assert any(expected_needle in msg for msg in messages)


async def test_blocks_since_last_update_uses_mechid():
    queried = []

    class FakeView:
        block = 500

        async def at(self):
            return self

        async def query(self, item, params):
            queried.append((item, params))
            return [420, 480]

    delta = await epochs_reads.blocks_since_last_update(FakeView(), netuid=7, uid=1, mechid=2)
    assert delta == 20
    assert queried[0][1] == [2 * GLOBAL_MAX_SUBNET_COUNT + 7]
