"""`btcli bridge claim` accounts for a debt that the portal keeps under a number that names
no coin of the vault."""

from types import SimpleNamespace

import pytest

from bittensor import rails
from bittensor.cli.commands import bridge

OWNER = "0x" + "11" * 20
PORTAL = "0x" + "22" * 20
DOLLAR = 10**rails.HUB_DECIMALS


class _Portal:
    """The reads and the claim of a portal, with what it owes `OWNER` by coin number."""

    def __init__(self, debts, listed=False):
        self.debts = dict(debts)
        self.listed = listed
        self.claimed = []

    def eth_call(self, tx):
        if tx["data"] == rails.encode_owed(OWNER):
            return hex(sum(self.debts.values()))
        if tx["data"] == rails.encode_is_sanctioned(OWNER):
            return hex(self.listed)
        for number in range(20):
            if tx["data"] == rails.encode_owed_in(OWNER, number):
                return hex(self.debts.get(number, 0))
        raise AssertionError(tx)

    def submit(self, _app_ctx, _key, _to, *, data, **_kwargs):
        number = next(n for n in range(20) if data == rails.encode_claim(OWNER, n))
        self.claimed.append(number)
        self.debts[number] = 0
        return {"tx_hash": f"0x{number}"}


@pytest.fixture
def claim(monkeypatch):
    def run(portal, **options):
        shown = []
        output = SimpleNamespace(detail=lambda _title, rows, record: shown.append((rows, record)))
        coins = [SimpleNamespace(number=1, symbol="USDC"), SimpleNamespace(number=2, symbol="USDS")]
        spoke = SimpleNamespace(portal=PORTAL, rpc_url="http://rpc.invalid", coins=coins)
        monkeypatch.setattr(bridge, "ctx_of", lambda _ctx: SimpleNamespace(output=output))
        monkeypatch.setattr(bridge, "_spoke", lambda *_: spoke)
        monkeypatch.setattr(bridge, "_spoke_rpc", lambda *_: portal)
        monkeypatch.setattr(bridge, "_key_info", lambda *_: SimpleNamespace(address=OWNER))
        monkeypatch.setattr(bridge, "_run_evm", lambda _ctx, op: op())
        monkeypatch.setattr(bridge, "_submit_evm_tx", portal.submit)
        arguments = {"to": None, "coin_number": None, "key": None, "spoke_name": None}
        command = bridge.claim
        while hasattr(command, "__wrapped__"):
            command = command.__wrapped__
        command(None, **{**arguments, "manifest": None, **options})
        return shown[-1]

    return run


def test_a_debt_under_an_unknown_number_is_reported(claim):
    portal = _Portal({9: 5 * DOLLAR, 1: 2 * DOLLAR})
    rows, record = claim(portal)
    assert portal.claimed == [1]
    assert record["paid"] == 2 * DOLLAR
    assert record["owed"] == 5 * DOLLAR
    assert record["other_numbers"] == 5 * DOLLAR
    assert "$5" in rows["other numbers"]
    assert "--coin-number" in rows["other numbers"]


def test_the_number_of_the_event_collects_it(claim):
    portal = _Portal({9: 5 * DOLLAR})
    rows, record = claim(portal, coin_number=9)
    assert portal.claimed == [9]
    assert record["paid"] == 5 * DOLLAR
    assert record["owed"] == 0
    assert "other numbers" not in rows


def test_a_known_number_is_claimed_once(claim):
    portal = _Portal({1: 2 * DOLLAR})
    rows, record = claim(portal, coin_number=1)
    assert portal.claimed == [1]
    assert record["owed"] == 0
    assert "other numbers" not in rows


def test_a_listed_address_sees_the_whole_debt(claim):
    portal = _Portal({9: 5 * DOLLAR}, listed=True)
    _rows, record = claim(portal)
    assert portal.claimed == []
    assert record["frozen"] == 5 * DOLLAR
