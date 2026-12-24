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
