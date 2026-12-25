"""The bridge commands refuse an RPC that serves another chain than the manifest names."""

from types import SimpleNamespace

import pytest
import typer

from bittensor.cli.commands import bridge


class _Output:
    def __init__(self):
        self.errors = []

    def error(self, message):
        self.errors.append(message)


def _spoke():
    return SimpleNamespace(name="base", chain_id=8453, rpc_url="http://rpc.invalid")


def test_an_rpc_of_another_chain_is_refused(monkeypatch):
    monkeypatch.setattr(bridge.evm_rpc.EvmRpc, "chain_id", lambda self: 84532)
    app_ctx = SimpleNamespace(output=_Output())
    with pytest.raises(typer.Exit):
        bridge._spoke_rpc(app_ctx, _spoke())
    assert "84532" in app_ctx.output.errors[0]


def test_the_manifests_chain_passes(monkeypatch):
    monkeypatch.setattr(bridge.evm_rpc.EvmRpc, "chain_id", lambda self: 8453)
    app_ctx = SimpleNamespace(output=_Output())
    assert isinstance(bridge._spoke_rpc(app_ctx, _spoke()), bridge.evm_rpc.EvmRpc)
    assert app_ctx.output.errors == []


def test_amounts_that_are_not_finite_are_refused():
    app_ctx = SimpleNamespace(output=_Output())
    for text in ("NaN", "Infinity", "-Infinity", "sNaN"):
        with pytest.raises(typer.Exit):
            bridge._units(app_ctx, text, 6, "--amount")
    assert bridge._units(app_ctx, "1.5", 6, "--amount") == 1_500_000


def test_the_least_accepted_is_exact_for_large_quotes():
    quote = 123_456_789_012_345_678_901
    assert bridge._min_out(quote, 0.05) == quote * 950_000 // 1_000_000
    assert bridge._min_out(quote, 0.0) == quote


def test_the_preview_shows_the_minimum_that_the_call_carries():
    from bittensor.intents.rails import _sent_min_out

    call = SimpleNamespace(
        value={"call_args": [{"name": "amount_in", "value": 5}, {"name": "min_out", "value": 7}]}
    )
    assert _sent_min_out(call) == 7
    assert _sent_min_out(None) is None
    assert _sent_min_out(SimpleNamespace(value={"call_args": []})) is None


def test_a_subnet_allowlist_does_not_pass_the_rails_intents():
    from bittensor.intents import rails

    for cls in (
        rails.TransferTusd,
        rails.SwapPool,
        rails.AddPoolLiquidity,
        rails.RemovePoolLiquidity,
        rails.BridgeOut,
    ):
        assert cls.affects_all_subnets(None) is True
