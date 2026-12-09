"""The lending opens take one size and fill the other side from the chain quote.

The collateral they fill in has a cushion for a move of the pool between the quote
and the open. The tests model the chain's own checks of an open to show that a move
inside the tolerance passes them and a move outside it does not.
"""

from __future__ import annotations

import math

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


def chain_short_open(params: dict, proceeds: int, size: int, cover_bps: int = 40_000):
    """The chain's checks of `open_short` that read the pool, on the pool as it is
    at the open: the price bound, then the cover (`SPEC-v2.3.md`, sections 3 and 4).

    `proceeds` is what the sale pays at the open and `size` is the alpha at the spot
    price of that block. Returns the error the chain would give, or None.
    """
    if proceeds < params["min_tao_out"]:
        return "SlippageExceeded"
    cover = math.ceil(max(proceeds, size) * cover_bps / 10_000)
    if params["collateral"] + proceeds < cover:
        return "CoverageNotMet"
    return None


def chain_long_open(params: dict, lifted_alpha: int, required_alpha: int):
    """The chain's cover check of `open_long` and `open_buy_long`, on the pool as it
    is at the open (`SPEC-longs.md`, section 4). Returns the error, or None."""
    if params["collateral_alpha"] + lifted_alpha < required_alpha:
        return "CoverageNotMet"
    return None


async def _short_plan(args: dict, free: int = 10 * RAO):
    wallet = dev_wallet()
    fake = FakeSubstrate()
    fake.seed("System", "Account", [wallet.coldkey.ss58_address], {"data": {"free": free}})
    return await Client("local", substrate=fake).plan(build("open_short", args), wallet)


async def test_short_open_locks_the_cover_at_the_worst_price_the_tolerance_allows():
    plan = await _short_plan({"netuid": 1, "alpha": 1})
    assert plan.ok, plan.violations
    params = _call_params(plan)
    assert params["q"] == RAO
    # The fake quote: the sale pays 1 TAO and the cover is 4 TAO, so the least
    # collateral now is 3 TAO. With the default tolerance of 5% the price bound is
    # 0.95 TAO and the collateral is ceil(4 * 1.05) - 0.95 = 3.25 TAO.
    assert params["min_tao_out"] == 95 * RAO // 100
    assert params["collateral"] == 325 * RAO // 100
    assert plan.preview["min_collateral_tao"] == "3"
    assert plan.preview["collateral_tao"] == "3.25"
    assert any(effect.startswith("least collateral:") for effect in plan.effects)
    assert any(effect.startswith("you lock:") for effect in plan.effects)
    # A tolerance of zero is the bare minimum of the quote.
    bare = await _short_plan({"netuid": 1, "alpha": 1, "rate_tolerance": 0.0})
    assert _call_params(bare)["collateral"] == 3 * RAO


async def test_a_pool_move_inside_the_tolerance_no_longer_fails_a_short_open():
    params = _call_params(await _short_plan({"netuid": 1, "alpha": 1}))
    bare = {**params, "collateral": 3 * RAO}
    # The quote: a sale of 1 TAO for a size of 1 TAO. Three moves inside 5%.
    inside = [
        # The price rose 3% before the open: the sale pays more, and the cover is
        # on the larger amount.
        (103 * RAO // 100, 103 * RAO // 100),
        # The pool got thinner: the sale pays 4% less at the same spot price.
        (96 * RAO // 100, RAO),
        # The worst the tolerance allows: the price is 5% up and the sale pays the
        # price bound.
        (95 * RAO // 100, 105 * RAO // 100),
    ]
    for proceeds, size in inside:
        assert chain_short_open(params, proceeds, size) is None
        # The bare minimum of the quote failed each of them.
        assert chain_short_open(bare, proceeds, size) == "CoverageNotMet"
    # On the pool of the quote both pass.
    assert chain_short_open(params, RAO, RAO) is None
    assert chain_short_open(bare, RAO, RAO) is None


async def test_a_pool_move_outside_the_tolerance_still_fails_a_short_open():
    params = _call_params(await _short_plan({"netuid": 1, "alpha": 1}))
    # The price rose 8%: the cover is above what the cushion pays for.
    assert chain_short_open(params, RAO, 108 * RAO // 100) == "CoverageNotMet"
    # The price rose 10%, and the sale pays 2% more.
    assert chain_short_open(params, 102 * RAO // 100, 110 * RAO // 100) == "CoverageNotMet"
    # The sale pays 8% less: the price bound stops the open.
    assert chain_short_open(params, 92 * RAO // 100, RAO) == "SlippageExceeded"
    # A wider tolerance takes the same moves.
    wide = _call_params(await _short_plan({"netuid": 1, "alpha": 1, "rate_tolerance": 0.1}))
    assert chain_short_open(wide, RAO, 108 * RAO // 100) is None
    assert chain_short_open(wide, 102 * RAO // 100, 110 * RAO // 100) is None
    assert chain_short_open(wide, 92 * RAO // 100, RAO) is None


async def test_short_open_takes_a_collateral_of_your_own():
    plan = await _short_plan({"netuid": 1, "alpha": 1, "collateral": 5})
    assert plan.ok, plan.violations
    assert _call_params(plan)["collateral"] == 5 * RAO
    assert plan.preview["collateral_tao"] == "5"
    assert any("the amount you set" in effect for effect in plan.effects)
    # An amount below what the cover needs now is stopped before the signature.
    low = await _short_plan({"netuid": 1, "alpha": 1, "collateral": 2.5})
    assert not low.ok
    assert any("below" in violation for violation in low.violations)


async def test_short_open_stops_when_the_balance_cannot_pay():
    plan = await _short_plan({"netuid": 1, "alpha": 1}, free=RAO)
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
    # The fake quote needs 1.5 alpha in total and lifts 1, so the least collateral is
    # 0.5 alpha. The command locks 5% more: 0.525 alpha.
    assert params["collateral_alpha"] == 525 * RAO // 1_000
    assert any(effect.startswith("least collateral:") for effect in plan.effects)
    assert any(effect.startswith("you lock:") for effect in plan.effects)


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
    assert "--rate-tolerance" in short.output
    assert "--collateral" in short.output
    borrow = runner.invoke(app, ["borrow", "open", "--help"])
    assert borrow.exit_code == 0, borrow.output
    assert "--alpha" in borrow.output
    assert "--tao" in borrow.output
    assert "--hotkey" in borrow.output
    # The cushion and the amount of your own.
    assert "--rate-tolerance" in borrow.output
    assert "--collateral" in borrow.output
    long = runner.invoke(app, ["long", "open", "--help"])
    assert long.exit_code == 0, long.output
    assert "--alpha" in long.output
    assert "--tao" in long.output
    assert "--hotkey" in long.output
    assert "--rate-tolerance" in long.output
    assert "--collateral" in long.output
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
    # The fake quote needs 1.5 alpha in total and lifts 1, so the least collateral is
    # 0.5 alpha. The command locks 5% more: 0.525 alpha.
    assert params["collateral_alpha"] == 525 * RAO // 1_000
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


LONG_KINDS = [("open_long", "quote_open_long"), ("open_buy_long", "quote_open_buy_long")]


def _linear_long_quote(per_tao: float):
    """A fake open quote of a long: a loan of `L` TAO takes `L` alpha out of the pool
    and its cover asks for `per_tao * L` alpha, so its least collateral is
    `(per_tao - 1) * L` alpha."""

    def quote(params: list) -> dict:
        lifted_tao = int(params[1])
        return {
            "Ok": {
                "lifted_alpha": lifted_tao,
                "required_alpha": int(lifted_tao * per_tao),
                "alpha_bought": lifted_tao * 9 // 10,
            }
        }

    return quote


def _long_market(method: str, per_tao: float = 1.5) -> FakeSubstrate:
    """A chain whose open quote of a long is linear, with 10 alpha staked."""
    fake = FakeSubstrate()
    fake.seed_runtime("LendingRuntimeApi", method, _linear_long_quote(per_tao))
    fake.seed_runtime(
        "StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid", {"stake": 10 * RAO}
    )
    return fake


async def _long_plan(op: str, method: str, args: dict, per_tao: float = 1.5):
    plan = await Client("local", substrate=_long_market(method, per_tao)).plan(
        build(op, {"netuid": 1, "hotkey_ss58": BOB_HOT, **args}), dev_wallet()
    )
    assert plan.ok, plan.violations
    return _call_params(plan)


@pytest.mark.parametrize(("op", "method"), LONG_KINDS)
async def test_a_pool_move_inside_the_tolerance_no_longer_fails_a_long_open(op, method):
    # --tao: the least collateral of a loan of 2 TAO is 1 alpha, and the command
    # locks 5% more.
    named_tao = await _long_plan(op, method, {"tao": 2})
    assert named_tao["lifted_tao"] == 2 * RAO
    assert named_tao["collateral_alpha"] == 105 * RAO // 100
    # --alpha: 1 alpha covers a loan of 2 TAO with nothing to spare. The command
    # borrows the most that 1 / 1.05 alpha covers: 1.904761905 TAO.
    named_alpha = await _long_plan(op, method, {"alpha": 1})
    assert named_alpha["collateral_alpha"] == RAO
    assert named_alpha["lifted_tao"] == 1_904_761_905
    for params in (named_tao, named_alpha):
        lifted = params["lifted_tao"]
        bare = {**params, "collateral_alpha": lifted // 2}
        # The pool of the quote: the cover asks for 1.5 alpha for each TAO.
        assert chain_long_open(params, lifted, lifted * 150 // 100) is None
        # The pool moved before the open, and the least collateral rose 4%: the cover
        # asks for 1.52 alpha for each TAO. The bare minimum of the quote fails.
        assert chain_long_open(params, lifted, lifted * 152 // 100) is None
        assert chain_long_open(bare, lifted, lifted * 152 // 100) == "CoverageNotMet"
        # The most the tolerance takes: a rise of 5%, to 1.525 alpha for each TAO.
        assert chain_long_open(params, lifted, lifted * 1_525 // 1_000) is None


@pytest.mark.parametrize(("op", "method"), LONG_KINDS)
async def test_a_pool_move_outside_the_tolerance_still_fails_a_long_open(op, method):
    for args in ({"tao": 2}, {"alpha": 1}):
        params = await _long_plan(op, method, args)
        lifted = params["lifted_tao"]
        # The least collateral rose 12%: 1.56 alpha for each TAO.
        assert chain_long_open(params, lifted, lifted * 156 // 100) == "CoverageNotMet"
        # A wider tolerance takes that move.
        wide = await _long_plan(op, method, {**args, "rate_tolerance": 0.15})
        lifted = wide["lifted_tao"]
        assert chain_long_open(wide, lifted, lifted * 156 // 100) is None


@pytest.mark.parametrize(("op", "method"), LONG_KINDS)
async def test_long_open_takes_a_collateral_of_your_own(op, method):
    params = await _long_plan(op, method, {"tao": 2, "collateral": 1.3})
    assert params["lifted_tao"] == 2 * RAO
    assert params["collateral_alpha"] == 13 * RAO // 10
    # An amount below what the cover needs now is stopped before the signature.
    low = await Client("local", substrate=_long_market(method)).plan(
        build(op, {"netuid": 1, "hotkey_ss58": BOB_HOT, "tao": 2, "collateral": 0.9}),
        dev_wallet(),
    )
    assert not low.ok
    assert any("does not meet the cover" in violation for violation in low.violations)
    # --alpha already names the alpha to lock.
    with pytest.raises(ValueError, match="--alpha or --collateral"):
        build(op, {"netuid": 1, "hotkey_ss58": BOB_HOT, "alpha": 1, "collateral": 1})


class _View:
    @staticmethod
    def balance(rao: int, netuid: int) -> int:
        return rao


def _short_info(**position) -> dict:
    return {
        "netuid": 3,
        "position": {
            "q": 10,
            "proceeds": 20,
            "collateral": 30,
            "opened_at": 1,
            "charge_by": 2,
            "overdue": False,
            **position,
        },
        "notional": 40,
        "rate_bps": 1_800,
        "ends_from": 5,
        "ends_by": 6,
        "custody": "custody",
    }


@pytest.mark.parametrize(
    ("position", "kind", "lifted"),
    [
        ({"kind": "Lift", "lifted_tao": 7}, "lift", 7),
        ({"kind": {"Lift": None}, "lifted_tao": 7}, "lift", 7),
        ({"kind": "Mint", "lifted_tao": 0}, "mint", 0),
        ({}, "mint", 0),
    ],
)
def test_a_short_reports_its_kind_and_the_tao_it_lifted(position, kind, lifted):
    from bittensor.cli.commands.lending import _short_fields
    from bittensor.reads.lending import _short_record

    short = _short_record(_View(), "alice", _short_info(**position))
    assert (short["kind"], short["lifted_tao"]) == (kind, lifted)
    fields = _short_fields(
        short, {"interest_tao": 0, "buyback_cost_tao": 1, "refund_tao": 2}, 0, 12.0
    )
    assert fields["kind"] == ("lifted from the pool" if kind == "lift" else "minted")
    assert ("lifted from the pool" in fields["locked"]) == (kind == "lift")


@pytest.mark.parametrize("kind, variant", [("lift", "Lift"), ("MINT", "Mint")])
async def test_set_short_funding_sends_the_chain_kind(kind, variant):
    intent = build("set_short_funding", {"kind": kind})
    assert intent.wraps[0] == ("Lending", "set_short_funding")
    call = await intent.build(FakeSubstrate(), dev_wallet())
    params = call.params if hasattr(call, "params") else call[2]
    assert params == {"kind": variant}


def test_set_short_funding_rejects_an_unknown_kind():
    with pytest.raises(Exception, match="lift, mint"):
        build("set_short_funding", {"kind": "borrow"})


@pytest.mark.parametrize("stored, shown", [(None, "lift"), ("Lift", "lift"), ("Mint", "mint")])
async def test_lending_params_reports_the_funding_of_new_shorts(stored, shown):
    fake = FakeSubstrate()
    if stored is not None:
        fake.seed("Lending", "ShortFunding", [], stored)
    params = await (await Client("local", substrate=fake).at()).read("lending_params")
    assert params["short_funding"] == shown


async def test_lending_params_on_a_runtime_without_the_switch_reports_minted_shorts():
    fake = FakeSubstrate()
    fake.missing_storage.add(("Lending", "ShortFunding"))
    params = await (await Client("local", substrate=fake).at()).read("lending_params")
    assert params["short_funding"] == "mint"


def test_set_short_funding_has_a_root_command():
    result = runner.invoke(app, ["set-short-funding", "--help"])
    assert result.exit_code == 0, result.output
    assert "--kind" in result.output
