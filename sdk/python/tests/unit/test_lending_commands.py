"""The lending opens take one size and fill the other side from the chain quote."""

from __future__ import annotations

import pytest
from typer.testing import CliRunner

from bittensor.cli.commands.lending import app
from bittensor.client import Client
from bittensor.intents import build
from bittensor.intents.registry import REGISTRY
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import BOB_HOT, dev_wallet

RAO = 10**9
runner = CliRunner()


@pytest.fixture()
def client() -> Client:
    return Client("local", substrate=FakeSubstrate())


def _call_params(plan):
    call = plan.call
    return call.params if hasattr(call, "params") else call[2]


async def test_short_open_locks_the_quoted_collateral():
    wallet = dev_wallet()
    fake = FakeSubstrate()
    fake.seed("System", "Account", [wallet.coldkey.ss58_address], {"data": {"free": 10 * RAO}})
    plan = await Client("local", substrate=fake).plan(
        build("open_short", {"netuid": 1, "alpha": 1}), wallet
    )
    assert plan.ok, plan.violations
    assert _call_params(plan)["q"] == RAO
    assert _call_params(plan)["collateral"] == 3 * RAO
    assert plan.preview["min_collateral_tao"] == "3"
    assert any(effect.startswith("least collateral:") for effect in plan.effects)


async def test_short_open_stops_when_the_balance_cannot_pay():
    fake = FakeSubstrate()
    wallet = dev_wallet()
    fake.seed("System", "Account", [wallet.coldkey.ss58_address], {"data": {"free": RAO}})
    plan = await Client("local", substrate=fake).plan(
        build("open_short", {"netuid": 1, "alpha": 1}), wallet
    )
    assert not plan.ok
    assert any("cannot pay" in violation for violation in plan.violations)


async def test_borrow_open_tao_locks_the_least_alpha(client):
    plan = await client.plan(
        build("open_long", {"netuid": 1, "tao": 1, "hotkey_ss58": BOB_HOT}),
        dev_wallet(),
    )
    assert plan.ok, plan.violations
    params = _call_params(plan)
    assert params["lifted_tao"] == RAO
    # The fake quote needs 1.5 alpha in total and lifts 1, so the collateral is 0.5.
    assert params["collateral_alpha"] == RAO // 2
    assert any(effect.startswith("least collateral:") for effect in plan.effects)


async def test_borrow_open_alpha_borrows_the_most_under_the_cap(client):
    plan = await client.plan(
        build("open_long", {"netuid": 1, "alpha": 1, "hotkey_ss58": BOB_HOT}),
        dev_wallet(),
    )
    assert plan.ok, plan.violations
    params = _call_params(plan)
    assert params["collateral_alpha"] == RAO
    # The fake market leaves 9 TAO under the lift cap, and 1 alpha covers every loan.
    assert params["lifted_tao"] == 9 * RAO
    assert any(effect.startswith("most you can borrow:") for effect in plan.effects)


def test_borrow_open_rejects_both_sides_and_neither():
    with pytest.raises(ValueError, match="not both"):
        build("open_long", {"netuid": 1, "tao": 1, "alpha": 1, "hotkey_ss58": BOB_HOT})
    with pytest.raises(ValueError, match="not both"):
        build("open_long", {"netuid": 1, "hotkey_ss58": BOB_HOT})


def test_lending_help_uses_the_page_commands():
    overview = runner.invoke(app, ["--help"])
    assert overview.exit_code == 0, overview.output
    assert "short" in overview.output
    assert "borrow" in overview.output
    # `borrow` is the walk-away long, and `long` is the buying long.
    assert "btcli lending borrow open" in overview.output
    assert "btcli lending long open" in overview.output
    assert "btcli lending open-short" not in overview.output
    assert "btcli lending open-long" not in overview.output
    short = runner.invoke(app, ["short", "open", "--help"])
    assert short.exit_code == 0, short.output
    assert "--alpha" in short.output
    assert "--collateral" not in short.output
    borrow = runner.invoke(app, ["borrow", "open", "--help"])
    assert borrow.exit_code == 0, borrow.output
    assert "--alpha" in borrow.output
    assert "--tao" in borrow.output
    assert "--hotkey" in borrow.output
    assert "--collateral" not in borrow.output
    long = runner.invoke(app, ["long", "open", "--help"])
    assert long.exit_code == 0, long.output
    assert "--alpha" in long.output
    assert "--tao" in long.output
    assert "--hotkey" in long.output
    assert "--rate-tolerance" in long.output
    assert "--collateral" not in long.output
    assert "--min-alpha-out" not in long.output
    close = runner.invoke(app, ["long", "close", "--help"])
    assert close.exit_code == 0, close.output
    switch = runner.invoke(app, ["set-buy-longing-enabled", "--help"])
    assert switch.exit_code == 0, switch.output


def test_borrow_and_long_are_two_chain_calls():
    assert REGISTRY["open_long"].wraps == (("Lending", "open_long"),)
    assert REGISTRY["close_long"].wraps == (("Lending", "close_long"),)
    assert REGISTRY["open_buy_long"].wraps == (("Lending", "open_buy_long"),)
    assert REGISTRY["close_buy_long"].wraps == (("Lending", "close_buy_long"),)
    assert REGISTRY["open_long"].cli_example == "btcli lending borrow open"
    assert REGISTRY["open_buy_long"].cli_example == "btcli lending long open"
    assert REGISTRY["set_buy_longing_enabled"].wraps[0] == (
        "Lending",
        "set_is_buy_longing_enabled",
    )


async def test_long_open_tao_locks_the_least_alpha_and_bounds_the_buy(client):
    plan = await client.plan(
        build("open_buy_long", {"netuid": 1, "tao": 1, "hotkey_ss58": BOB_HOT}),
        dev_wallet(),
    )
    assert plan.ok, plan.violations
    params = _call_params(plan)
    assert params["lifted_tao"] == RAO
    # The fake quote needs 1.5 alpha in total and lifts 1, so the collateral is 0.5.
    assert params["collateral_alpha"] == RAO // 2
    # The fake buy returns 0.9 alpha, and the default tolerance is taken off it.
    assert 0 < params["min_alpha_out"] < 9 * RAO // 10
    assert plan.preview["bought_alpha"] == "0.9"
    assert any(effect.startswith("the TAO buys:") for effect in plan.effects)
    assert any(effect.startswith("least accepted:") for effect in plan.effects)


async def test_long_open_alpha_borrows_the_most_under_the_cap(client):
    plan = await client.plan(
        build(
            "open_buy_long",
            {"netuid": 1, "alpha": 1, "hotkey_ss58": BOB_HOT, "rate_tolerance": 0.5},
        ),
        dev_wallet(),
    )
    assert plan.ok, plan.violations
    params = _call_params(plan)
    assert params["collateral_alpha"] == RAO
    assert params["lifted_tao"] == 9 * RAO
    assert params["min_alpha_out"] == 45 * RAO // 100


def test_long_open_rejects_both_sides_and_neither_like_a_borrow():
    with pytest.raises(ValueError, match="not both"):
        build("open_buy_long", {"netuid": 1, "tao": 1, "alpha": 1, "hotkey_ss58": BOB_HOT})
    with pytest.raises(ValueError, match="not both"):
        build("open_buy_long", {"netuid": 1, "hotkey_ss58": BOB_HOT})


async def test_long_close_takes_no_tao_from_the_wallet():
    wallet = dev_wallet()
    fake = FakeSubstrate()
    fake.seed("System", "Account", [wallet.coldkey.ss58_address], {"data": {"free": 0}})
    plan = await Client("local", substrate=fake).plan(
        build("close_buy_long", {"netuid": 1}), wallet
    )
    # A borrow close needs the borrowed TAO in the wallet. A long close does not.
    assert not any("more TAO" in violation for violation in plan.violations)
    assert plan.preview["repay_tao"] == "1"
    assert plan.preview["repay_alpha_sold"] == "1.1"
    assert plan.preview["collateral_returned_alpha"] == "0.3"


async def test_borrow_close_quote_tells_you_the_tao_you_still_need():
    wallet = dev_wallet()
    fake = FakeSubstrate()
    fake.seed("System", "Account", [wallet.coldkey.ss58_address], {"data": {"free": 0}})
    plan = await Client("local", substrate=fake).plan(build("close_long", {"netuid": 1}), wallet)
    text = " ".join(plan.violations)
    assert "you need" in text and "more TAO" in text
    assert plan.preview["repay_tao"] == "1"
