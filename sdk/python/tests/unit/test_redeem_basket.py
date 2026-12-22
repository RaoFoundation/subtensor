"""Unit tests for ``RedeemBasket``, ``basket_redeem_preview``, and ``btcli root redeem``."""

from __future__ import annotations

import asyncio
from decimal import Decimal

import pytest
from typer.testing import CliRunner

from bittensor.balance import Balance, UnitMismatchError
from bittensor.client import Client
from bittensor.intents import ALL, RedeemBasket
from bittensor.intents._money import beta_amount, gamma_units
from bittensor.result import BittensorError
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE, BOB_HOT


def _raw_preview(selected: int) -> dict:
    return {
        "hotkey": BOB_HOT,
        "owed_shares": 50_000_000_000,
        "shares": selected,
        "gross_tao": 12_500_000_000,
        "redeemable_tao": 12_000_000_000,
        "forfeited_tao_est": 500_000_000,
        "rows": 3,
        "rows_to_sell": 2,
        "dust_rows": 1,
        "swept": 0,
    }


def test_beta_amount_and_units_validation():
    assert beta_amount(15) == "15"
    assert beta_amount("15.25") == "15.25"
    assert beta_amount(Decimal("0.000000001")) == "0.000000001"
    assert beta_amount("all", allow_all=True) == ALL
    assert gamma_units("15.25") == 15_250_000_000
    assert gamma_units("0.000000001") == 1

    with pytest.raises(UnitMismatchError):
        beta_amount(Balance.from_tao(1))
    for bad, allow_all in [(0, False), (-1, False), ("all", False)]:
        with pytest.raises(BittensorError):
            beta_amount(bad, allow_all=allow_all)


@pytest.mark.parametrize(
    ("kwargs", "expected_shares", "expected_min", "expected_params"),
    [
        (
            {"shares": 15.5, "min_tao_out": 10.25},
            "15.5",
            Balance.from_tao(10.25),
            {"hotkey": BOB_HOT, "shares": 15_500_000_000, "min_tao_out": 10_250_000_000},
        ),
        (
            {"shares": "all"},
            ALL,
            Balance.from_tao(0),
            {"hotkey": BOB_HOT, "shares": None, "min_tao_out": 0},
        ),
    ],
)
def test_redeem_basket_build_partial_and_all(
    kwargs, expected_shares, expected_min, expected_params
):
    intent = RedeemBasket(hotkey_ss58=BOB_HOT, **kwargs)
    assert intent.shares == expected_shares
    assert intent.min_tao_out == expected_min
    assert intent.affects_all_subnets() is True
    assert intent.spend() is None
    call = asyncio.run(intent.build(FakeSubstrate(), None))
    assert (call.module, call.function, call.params) == (
        "SubtensorModule",
        "redeem_basket",
        expected_params,
    )


def test_basket_redeem_preview_shapes_record():
    seen: list[object] = []
    sub = FakeSubstrate()
    sub.seed_runtime(
        "BetaBasketRuntimeApi",
        "get_basket_redeem_preview",
        lambda params: (
            seen.append(params[2])
            or (_raw_preview(params[2]) if params[2] == 15_000_000_000 else None)
        ),
    )
    client = Client(substrate=sub)
    record = asyncio.run(
        client.read(
            "basket_redeem_preview",
            hotkey_ss58=BOB_HOT,
            coldkey_ss58=ALICE,
            shares_raw=15_000_000_000,
        )
    )
    assert record is not None
    assert (record["owed_shares_raw"], record["owed_beta"]) == (50_000_000_000, 50.0)
    assert (record["shares_raw"], record["beta"]) == (15_000_000_000, 15.0)
    assert (record["remaining_shares_raw"], record["remaining_beta"]) == (35_000_000_000, 35.0)
    assert record["gross_tao"] == Balance.from_tao(12.5)
    assert record["redeemable_tao"] == Balance.from_tao(12.0)
    assert record["forfeited_tao_est"] == Balance.from_tao(0.5)
    assert record["dust_rows"] == 1
    assert (
        asyncio.run(client.read("basket_redeem_preview", hotkey_ss58=BOB_HOT, coldkey_ss58=ALICE))
        is None
    )
    assert (
        asyncio.run(
            client.read(
                "basket_redeem_preview",
                hotkey_ss58=BOB_HOT,
                coldkey_ss58=ALICE,
                shares_raw=0,
            )
        )
        is None
    )
    assert seen == [15_000_000_000, None, 0]


def test_btcli_root_redeem_partial_all_and_empty_preview(monkeypatch):
    from bittensor.cli import context as cli_context
    from bittensor.cli.main import app

    sub = FakeSubstrate()
    sub.seed_runtime(
        "BetaBasketRuntimeApi",
        "get_basket_redeem_preview",
        lambda params: (
            None if params[2] == 999_000_000_000 else _raw_preview(params[2] or 50_000_000_000)
        ),
    )
    client = Client(substrate=sub)
    submitted: list[tuple] = []

    monkeypatch.setattr(cli_context.AppContext, "run", lambda self, fn: asyncio.run(fn(client)))
    monkeypatch.setattr(
        cli_context.AppContext,
        "submit",
        lambda self, intent, **kw: submitted.append((intent, kw)),
    )
    monkeypatch.setattr(
        "bittensor.cli.commands.root.resolve_position_wallet",
        lambda _ctx, _ck: ("default", ALICE),
    )

    runner = CliRunner()
    res = runner.invoke(
        app, ["root", "redeem", "--hotkey", BOB_HOT, "--shares", "15", "--max-slippage", "2"]
    )
    assert res.exit_code == 0, res.output
    intent, kw = submitted[-1]
    assert isinstance(intent, RedeemBasket)
    assert intent.shares == "15"
    assert intent.min_tao_out == Balance.from_tao(11.76)
    assert kw["card_sections"][0][0] == "Redeem"

    res_all = runner.invoke(app, ["root", "redeem", "--hotkey", BOB_HOT, "--all"])
    assert res_all.exit_code == 0, res_all.output
    assert submitted[-1][0].shares == ALL

    count_before = len(submitted)
    res_err = runner.invoke(app, ["root", "redeem", "--hotkey", BOB_HOT, "--shares", "999"])
    assert res_err.exit_code == 1
    assert len(submitted) == count_before
