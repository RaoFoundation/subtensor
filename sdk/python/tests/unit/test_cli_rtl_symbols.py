"""Token symbols never sit in front of amounts on a row.

A right-to-left subnet token symbol (ז, ى, ת, ש) followed by numbers lets a
bidi terminal that ignores Unicode isolates lay those numbers out right to
left: on `btcli stake list --all` the stake (α) and value (τ) columns looked
swapped for such subnets. Views that print amounts put the symbol last on the
row, and the isolate wrapper adds a left-to-right mark for terminals that skip
isolates.
"""

from __future__ import annotations

import re
import unicodedata
from types import SimpleNamespace

from bittensor.balance import Balance
from bittensor.cli.output import Output, _bidi_isolate
from bittensor.cli.root_helpers import render_validator_detail
from tests.harness.samples import ALICE_HOT

SUBNETS = {31: ("rec4ll", "ז"), 5: ("Hone", "ε"), 80: ("OpenRoboto", "ى")}


def output() -> Output:
    out = Output(json_mode=False)
    out.update_subnet_names({netuid: name for netuid, (name, _) in SUBNETS.items()})
    out.update_token_symbols({netuid: symbol for netuid, (_, symbol) in SUBNETS.items()})
    return out


def rtl_indexes(line: str) -> list[int]:
    return [i for i, ch in enumerate(line) if unicodedata.bidirectional(ch) in ("R", "AL")]


def assert_symbol_after_every_number(line: str) -> None:
    rtl = rtl_indexes(line)
    digits = [i for i, ch in enumerate(line) if ch.isdigit()]
    assert rtl and digits, line
    assert min(rtl) > max(digits), f"a right-to-left symbol precedes a number: {line!r}"


def test_isolate_adds_a_left_to_right_mark_after_rtl_symbols():
    assert _bidi_isolate("ז") == "⁨ז⁩‎"
    assert _bidi_isolate("ش") == "⁨ش⁩‎"
    assert _bidi_isolate("ε") == "ε"
    assert _bidi_isolate("τ") == "τ"


def test_stake_table_prints_the_symbol_after_the_amounts(capsys):
    groups = []
    for wallet, netuid, stake, value in (
        ("cold_a", 31, 1_234_567_890_123, 5_802_469_083),
        ("cold_b", 5, 3_000_000_000, 36_000_000),
        ("cold_c", 80, 1_250_000_000, 17_000_000),
    ):
        symbol = SUBNETS[netuid][1]
        position = {
            "stake": Balance(stake, netuid, symbol),
            "value": Balance(value, 0),
            "value_tao": value / 1e9,
            "hotkey": ALICE_HOT,
            "label": "validator",
            "named": True,
            "identity": False,
        }
        groups.append(
            {
                "wallet": wallet,
                "netuid": netuid,
                "stake": position["stake"],
                "value": position["value"],
                "value_tao": position["value_tao"],
                "positions": [position],
            }
        )

    output().stake_table("stake", groups, [], Balance(5_855_469_083, 0))

    lines = capsys.readouterr().out.splitlines()
    cold_a, cold_b, cold_c = (
        next(line for line in lines if line.lstrip().startswith(wallet))
        for wallet in ("cold_a", "cold_b", "cold_c")
    )
    for line in (cold_a, cold_c):
        assert_symbol_after_every_number(line)
    # Logical order under the header: netuid, then stake (α), then value (τ).
    assert re.search(r"31 \(rec4ll\)\s+1,234\.567890123\s+5\.802469083\s", cold_a)
    assert re.search(r"80 \(OpenRoboto\)\s+1\.250000000\s+0\.017000000\s", cold_c)
    assert cold_b.rstrip().endswith("ε")


def fund_holdings_row(out: Output, capsys, alpha) -> str:
    """The rendered subnet 31 row of a fund holding ``alpha`` there."""
    summary = {
        "hotkey": ALICE_HOT,
        "holdings": [
            {
                "netuid": 31,
                "alpha": alpha,
                "realizable_tao": Balance(5_700_000_000, 0),
                "spot_tao": Balance(5_802_469_083, 0),
            }
        ],
        "nav_tao": Balance(5_700_000_000, 0),
        "spot_nav_tao": Balance(5_802_469_083, 0),
        "deposited_tao": Balance(5_000_000_000, 0),
        "redeemed_tao": Balance(0, 0),
        "lifetime_return": None,
    }
    render_validator_detail(SimpleNamespace(output=out), summary, None)
    return next(line for line in capsys.readouterr().out.splitlines() if "rec4ll" in line)


def test_fund_holdings_print_the_symbol_after_the_amounts(capsys):
    row = fund_holdings_row(output(), capsys, Balance(1_234_567_890_123, 31, "ז"))
    assert_symbol_after_every_number(row)
    assert re.search(r"31 \(rec4ll\)\s+1,234\.567890123\s+τ5\.700000000\s+τ5\.802469083", row)
    assert row.rstrip().endswith("⁨ז⁩‎")  # isolated, like stake_table


def test_fund_holdings_strip_the_amounts_own_symbol(capsys):
    """The symbol cache can lag the chain; the amount carries its own unit."""
    stale = output()
    stale.update_token_symbols({31: "ى"})
    row = fund_holdings_row(stale, capsys, Balance(1_234_567_890_123, 31, "ז"))
    assert_symbol_after_every_number(row)
    assert re.search(r"31 \(rec4ll\)\s+1,234\.567890123\s+τ5\.700000000", row)
    assert row.rstrip().endswith("⁨ז⁩‎")


def test_fund_holdings_without_a_balance_use_the_known_symbol(capsys):
    row = fund_holdings_row(output(), capsys, "1,234.567890123ז")
    assert_symbol_after_every_number(row)
    assert re.search(r"31 \(rec4ll\)\s+1,234\.567890123\s+τ5\.700000000", row)
