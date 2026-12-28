"""`btcli bridge deposit` / `sell` refuse a payer that the hub's beta allowlist leaves out.

While `Rails.BetaAllowlistEnabled` is set, the hub refunds every order of a payer not on
`Rails.BetaAllowlist` (`NotAllowlisted`), and `RailsApi.quote_order` turns the list off
for its quote: the quote alone would show a delivery for an order that is always
refunded (audit 2026-12-28, M-2).
"""

import asyncio
from types import SimpleNamespace

import pytest
import typer

from bittensor.cli.commands import bridge

PAYER = "0x00000000000000000000000000000000000000AB"


class _Output:
    def __init__(self):
        self.errors = []

    def error(self, message):
        self.errors.append(message)


class _Client:
    def __init__(self, enabled, listed):
        self.enabled = enabled
        self.listed = listed
        self.reads = []

    async def query(self, item, params=None):
        self.reads.append((tuple(item), params))
        if tuple(item) == ("Rails", "BetaAllowlistEnabled"):
            return self.enabled
        if tuple(item) == ("Rails", "BetaAllowlist"):
            assert params == [PAYER.lower()]
            # A present unit value decodes as an empty tuple; a missing one as None.
            return () if self.listed else None
        raise AssertionError(f"unexpected query {item}")


def _ctx(client):
    return SimpleNamespace(output=_Output(), run=lambda work: asyncio.run(work(client)))


def test_an_unlisted_payer_is_refused_while_the_list_is_on():
    app_ctx = _ctx(_Client(enabled=True, listed=False))
    with pytest.raises(typer.Exit):
        bridge._require_beta_allowed(app_ctx, PAYER)
    assert "allowlist" in app_ctx.output.errors[0]
    assert PAYER in app_ctx.output.errors[0]


def test_a_listed_payer_passes():
    app_ctx = _ctx(_Client(enabled=True, listed=True))
    bridge._require_beta_allowed(app_ctx, PAYER)
    assert app_ctx.output.errors == []


def test_everyone_passes_while_the_list_is_off():
    client = _Client(enabled=False, listed=False)
    app_ctx = _ctx(client)
    bridge._require_beta_allowed(app_ctx, PAYER)
    assert app_ctx.output.errors == []
    assert [item for item, _ in client.reads] == [("Rails", "BetaAllowlistEnabled")]
