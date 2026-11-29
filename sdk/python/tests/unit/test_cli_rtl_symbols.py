"""Token symbols never sit in front of amounts on a row.

A right-to-left subnet token symbol (ז, ى, ת, ش) followed by numbers lets a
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

HOTKEY = "5CDZ527XwqjzK3bQq9NnVhUQ4i8ZNVaGrD2r3bS3Vd9Xyabc"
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
        ("payout", 31, 1_291_474_404_562, 6_077_500_324),
        ("resi", 5, 2_800_813_429, 33_709_811),
        ("templar", 80, 1_263_431_442, 17_207_211),
    ):
        symbol = SUBNETS[netuid][1]
        position = {
            "stake": Balance(stake, netuid, symbol),
            "value": Balance(value, 0),
            "value_tao": value / 1e9,
            "hotkey": HOTKEY,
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

    output().stake_table("stake", groups, [], Balance(6_128_417_346, 0))

    lines = capsys.readouterr().out.splitlines()
    payout = next(line for line in lines if line.lstrip().startswith("payout"))
    templar = next(line for line in lines if line.lstrip().startswith("templar"))
    resi = next(line for line in lines if line.lstrip().startswith("resi"))
    for line in (payout, templar):
        assert_symbol_after_every_number(line)
    # Logical order under the header: netuid, then stake (α), then value (τ).
    assert re.search(r"31 \(rec4ll\)\s+1,291\.474404562\s+6\.077500324\s", payout)
    assert re.search(r"80 \(OpenRoboto\)\s+1\.263431442\s+0\.017207211\s", templar)
    assert resi.rstrip().endswith("ε")


def test_fund_holdings_print_the_symbol_after_the_amounts(capsys):
    summary = {
        "hotkey": HOTKEY,
        "holdings": [
            {
                "netuid": 31,
                "alpha": Balance(1_291_474_404_562, 31, "ז"),
                "realizable_tao": Balance(6_000_000_000, 0),
                "spot_tao": Balance(6_077_500_324, 0),
            }
        ],
        "nav_tao": Balance(6_000_000_000, 0),
        "spot_nav_tao": Balance(6_077_500_324, 0),
        "deposited_tao": Balance(5_000_000_000, 0),
        "redeemed_tao": Balance(0, 0),
        "lifetime_return": None,
    }

    render_validator_detail(SimpleNamespace(output=output()), summary, None)

    row = next(line for line in capsys.readouterr().out.splitlines() if "rec4ll" in line)
    assert_symbol_after_every_number(row)
    assert re.search(r"31 \(rec4ll\)\s+1,291\.474404562\s+τ6\.000000000\s+τ6\.077500324", row)
