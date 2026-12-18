"""Token symbols never sit in front of amounts or addresses on a row.

A right-to-left subnet token symbol (ז, ى, ת, ش) followed by digits lets a
bidi terminal lay those digits out right to left:
- In `stake_table` (`btcli stake list`, `btcli wallet inspect`) and the root
  fund-holdings view, an RTL symbol before the amounts causes bidi terminals
  that ignore Unicode isolates to render `stake (α)` and `value (τ)` swapped.
- In `stake_list` (`btcli wallet overview`, `btcli lock list`), an unisolated
  trailing RTL symbol on the leaf balance (`1,234.567890123ז  5GrwvaEF…`)
  merges with an unnamed SS58 hotkey's leading `5` even in modern Unicode 6.3+
  bidi terminals (e.g. VTE / GNOME Terminal).

These views print bare amounts and put the isolated token symbol last on its
line, and `_bidi_isolate` appends a left-to-right mark for terminals that skip
isolates.
"""

from __future__ import annotations

import re
import unicodedata
from types import SimpleNamespace

from rich.cells import cell_len

from bittensor.balance import Balance
from bittensor.cli.helpers import annotate_stake_groups_with_locks
from bittensor.cli.output import Output, _bidi_isolate
from bittensor.cli.root_helpers import render_validator_detail
from tests.harness.samples import ALICE_HOT

SUBNETS = {
    31: ("rec4ll", "ז"),
    5: ("Hone", "ε"),
    80: ("OpenRoboto", "ى"),
    90: ("Ogham", "\u1680"),
}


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


def test_isolate_wraps_rtl_symbols_with_lrm_before_and_after():
    assert _bidi_isolate("ז") == "\u200e\u2068ז\u2069\u200e"
    assert _bidi_isolate("ش") == "\u200e\u2068ش\u2069\u200e"
    assert cell_len(_bidi_isolate("ז")) == 1
    assert cell_len(_bidi_isolate("ش")) == 1
    assert _bidi_isolate("ε") == "ε"
    assert _bidi_isolate("τ") == "τ"
    assert _bidi_isolate("\u1680") == "\u1680"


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


def test_stake_table_strips_the_amounts_own_symbol_when_cache_lags(capsys):
    """The symbol cache can lag the chain; stake_table strips each Balance's own unit."""
    stale = output()
    stale.update_token_symbols({31: "ى"})
    position = {
        "stake": Balance(1_234_567_890_123, 31, "ז"),
        "value": Balance(5_802_469_083, 0),
        "value_tao": 5.802469083,
        "hotkey": ALICE_HOT,
        "label": "validator",
        "named": True,
        "identity": False,
    }
    group = {
        "wallet": "cold_a",
        "netuid": 31,
        "stake": position["stake"],
        "value": position["value"],
        "value_tao": position["value_tao"],
        "locked": Balance(100_000_000_000, 31, "ז"),
        "positions": [position],
    }

    stale.stake_table("stake", [group], [], Balance(5_802_469_083, 0))

    row = next(line for line in capsys.readouterr().out.splitlines() if "rec4ll" in line)
    assert_symbol_after_every_number(row)
    assert re.search(
        r"31 \(rec4ll\)\s+1,234\.567890123\s+100\.000000000\s+5\.802469083\s",
        row,
    )
    assert row.rstrip().endswith("\u200e\u2068ז\u2069\u200e")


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
    assert row.rstrip().endswith("\u200e\u2068ז\u2069\u200e")  # isolated, like stake_table


def test_fund_holdings_strip_the_amounts_own_symbol(capsys):
    """The symbol cache can lag the chain; the amount carries its own unit."""
    stale = output()
    stale.update_token_symbols({31: "ى"})
    row = fund_holdings_row(stale, capsys, Balance(1_234_567_890_123, 31, "ז"))
    assert_symbol_after_every_number(row)
    assert re.search(r"31 \(rec4ll\)\s+1,234\.567890123\s+τ5\.700000000", row)
    assert row.rstrip().endswith("\u200e\u2068ז\u2069\u200e")


def test_fund_holdings_without_a_balance_use_the_known_symbol(capsys):
    row = fund_holdings_row(output(), capsys, "1,234.567890123ז")
    assert_symbol_after_every_number(row)
    assert re.search(r"31 \(rec4ll\)\s+1,234\.567890123\s+τ5\.700000000", row)


def test_stake_table_strips_preformatted_string_symbol_when_cache_lags(capsys):
    """`netuid_groups` stringifies Balances before handing them to Output."""
    stale = output()
    stale.update_token_symbols({31: "ى"})
    position = {
        "stake": str(Balance(1_234_567_890_123, 31, "ז")),
        "value": str(Balance(5_802_469_083, 0)),
        "value_tao": 5.802469083,
        "hotkey": ALICE_HOT,
        "label": "validator",
        "named": True,
        "identity": False,
    }
    group = {
        "wallet": "cold_a",
        "netuid": 31,
        "stake": position["stake"],
        "value": position["value"],
        "value_tao": position["value_tao"],
        "locked": str(Balance(100_000_000_000, 31, "ז")),
        "positions": [position],
    }

    stale.stake_table("stake", [group], [], Balance(5_802_469_083, 0))

    row = next(line for line in capsys.readouterr().out.splitlines() if "rec4ll" in line)
    assert_symbol_after_every_number(row)
    assert re.search(
        r"31 \(rec4ll\)\s+1,234\.567890123\s+100\.000000000\s+5\.802469083\s",
        row,
    )
    assert row.rstrip().endswith("\u200e\u2068ז\u2069\u200e")


def test_stake_list_keeps_rtl_symbols_off_amount_and_ss58_leaf_lines(capsys):
    """In `stake_list`, a trailing RTL unit before an unnamed SS58 hotkey (`5...`)
    reorders the leading `5` onto the stake amount even in VTE/GNOME Terminal."""
    groups = [
        {
            "netuid": 31,
            "note": f"lock → {ALICE_HOT}",
            "stake": str(Balance(1_234_567_890_123, 31, "ז")),
            "value": str(Balance(5_802_469_083, 0)),
            "value_tao": 5.802469083,
            "positions": [
                {
                    "stake": str(Balance(1_234_567_890_123, 31, "ז")),
                    "value": str(Balance(5_802_469_083, 0)),
                    "value_tao": 5.802469083,
                    "hotkey": ALICE_HOT,
                    "label": ALICE_HOT,
                    "named": False,
                    "identity": False,
                    "uid": 12,
                    "take": 0.18,
                }
            ],
        },
        {
            "netuid": 0,
            "stake": str(Balance(10_000_000_000, 0)),
            "value": str(Balance(10_000_000_000, 0)),
            "value_tao": 10.0,
            "positions": [
                {
                    "stake": str(Balance(10_000_000_000, 0)),
                    "value": str(Balance(10_000_000_000, 0)),
                    "value_tao": 10.0,
                    "hotkey": ALICE_HOT,
                    "label": ALICE_HOT,
                    "named": False,
                    "identity": False,
                }
            ],
        },
    ]

    out = output()
    out._out = out._out.__class__(width=140, color_system=None)
    out.stake_list(
        "stake (per-subnet currency: TAO on netuid 0, alpha elsewhere)",
        groups,
        [],
        Balance(15_802_469_083, 0),
    )

    lines = capsys.readouterr().out.splitlines()
    header_31 = next(line for line in lines if "netuid 31 (rec4ll)" in line)
    total_31 = next(line for line in lines if "τ5.802469083" in line)
    leaf_31 = next(line for line in lines if "uid 12" in line)
    header_0 = next(line for line in lines if "└── netuid 0" in line)
    total_0 = next(line for line in lines if "τ10.000000000" in line)

    assert "netuid 31 (rec4ll) \u200e\u2068ז\u2069\u200e  lock → " in header_31
    assert not rtl_indexes(total_31)
    assert re.search(r"1,234\.567890123\s+τ5\.802469083", total_31)
    assert not rtl_indexes(leaf_31)
    assert re.search(rf"1,234\.567890123\s+{re.escape(ALICE_HOT)}\s+uid 12", leaf_31)
    assert header_0.rstrip().endswith("τ")
    assert re.search(r"10\.000000000\s+τ10\.000000000", total_0)


def test_stake_list_strips_preformatted_string_symbol_when_cache_lags(capsys):
    stale = output()
    stale.update_token_symbols({31: "ى"})
    groups = [
        {
            "netuid": 31,
            "stake": str(Balance(1_234_567_890_123, 31, "ז")),
            "value": str(Balance(5_802_469_083, 0)),
            "value_tao": 5.802469083,
            "positions": [
                {
                    "stake": str(Balance(1_234_567_890_123, 31, "ז")),
                    "value": str(Balance(5_802_469_083, 0)),
                    "value_tao": 5.802469083,
                    "hotkey": ALICE_HOT,
                    "label": ALICE_HOT,
                    "named": False,
                    "identity": False,
                }
            ],
        }
    ]

    stale.stake_list("stake", groups, [], Balance(5_802_469_083, 0))

    lines = capsys.readouterr().out.splitlines()
    header_31 = next(line for line in lines if "netuid 31 (rec4ll)" in line)
    leaf_31 = next(line for line in lines if ALICE_HOT in line)
    assert header_31.rstrip().endswith("\u200e\u2068ז\u2069\u200e")
    assert not rtl_indexes(leaf_31)
    assert "ז" not in leaf_31
    assert "ى" not in leaf_31


def test_stake_table_preserves_subnet_90_ogham_space_symbol(capsys):
    """Subnet 90's token symbol is U+1680 (OGHAM SPACE MARK, category Zs).
    `str.rstrip()` and regex `\\s` both match U+1680, so stake_table must not
    strip it from the end of the row and `_amount_unit` must still detect it
    on a stale cache."""
    stale = output()
    stale.update_token_symbols({90: "α₉₀"})
    position = {
        "stake": str(Balance(1_234_567_890_123, 90, "\u1680")),
        "value": str(Balance(5_802_469_083, 0)),
        "value_tao": 5.802469083,
        "hotkey": ALICE_HOT,
        "label": "validator",
        "named": True,
        "identity": False,
    }
    group = {
        "wallet": "cold_a",
        "netuid": 90,
        "stake": position["stake"],
        "value": position["value"],
        "value_tao": position["value_tao"],
        "positions": [position],
    }

    stale.stake_table("stake", [group], [], Balance(5_802_469_083, 0))

    row = next(line for line in capsys.readouterr().out.splitlines() if "Ogham" in line)
    assert re.search(r"90 \(Ogham\)[ ]+1,234\.567890123[ ]+5\.802469083[ ]", row)
    assert "\u1680" not in row.split("validator")[0]
    assert row.rstrip(" \t\r\n").endswith("\u1680")


def test_stake_list_availability_note_uses_bare_amounts(capsys):
    """`availability_note` starts with digits before `locked · <free> free`;
    an RTL unit there flips the entire line RTL under auto-direction bidi."""
    groups = [
        {
            "netuid": 31,
            "stake": str(Balance(1_234_567_890_123, 31, "ז")),
            "value": str(Balance(5_802_469_083, 0)),
            "value_tao": 5.802469083,
            "positions": [
                {
                    "stake": str(Balance(1_234_567_890_123, 31, "ז")),
                    "value": str(Balance(5_802_469_083, 0)),
                    "value_tao": 5.802469083,
                    "hotkey": ALICE_HOT,
                    "label": ALICE_HOT,
                    "named": False,
                    "identity": False,
                }
            ],
        }
    ]
    annotate_stake_groups_with_locks(
        groups,
        locks_by_netuid={31: {"hotkey": ALICE_HOT}},
        availability_by_netuid={
            31: {
                "locked": Balance(100_000_000_000, 31, "ז"),
                "available": Balance(1_134_567_890_123, 31, "ז"),
            }
        },
        hotkey_names={},
    )
    assert groups[0]["availability_note"] == "100.000000000 locked · 1,134.567890123 free"

    out = output()
    out._out = out._out.__class__(width=140, color_system=None)
    out.stake_list("stake", groups, [], Balance(5_802_469_083, 0))

    lines = capsys.readouterr().out.splitlines()
    avail_line = next(line for line in lines if "locked ·" in line)
    assert not rtl_indexes(avail_line)
    assert "100.000000000 locked · 1,134.567890123 free" in avail_line


def test_conviction_list_and_metagraph_isolate_rtl_balance_units(capsys):
    out = output()
    out._out = out._out.__class__(width=140, color_system=None)

    out.conviction_list(
        "conviction",
        total={
            "locked": str(Balance(1_234_567_890_123, 31, "ז")),
            "conviction": str(Balance(1_234_567_890_123, 31, "ז")),
            "summary": "context only",
        },
        positions=[
            {
                "hotkey": ALICE_HOT,
                "label": ALICE_HOT,
                "named": False,
                "identity": False,
                "locked": str(Balance(1_234_567_890_123, 31, "ז")),
                "conviction": str(Balance(1_234_567_890_123, 31, "ז")),
                "detail": "= 12.34% of threshold · ready",
            }
        ],
        parameters=[
            (
                "takeover threshold",
                str(Balance(10_000_000_000_000, 31, "ז")),
                "18% of eligible alpha",
            )
        ],
        explanation=[],
        json_payload={},
    )
    conv_lines = capsys.readouterr().out.splitlines()
    conv_leaf = next(line for line in conv_lines if "= 12.34%" in line)
    threshold_line = next(line for line in conv_lines if "takeover threshold" in line)
    assert "\u200e1,234.567890123ז\u200e  = 12.34%" in conv_leaf
    assert "\u200e10,000.000000000ז\u200e  18% of eligible alpha" in threshold_line

    out.metagraph(
        "metagraph netuid 31",
        sections=[],
        tree_label="neurons 1",
        neurons=[
            {
                "uid": 0,
                "hotkey": ALICE_HOT,
                "label": ALICE_HOT,
                "named": False,
                "identity": False,
                "validator": True,
                "active": True,
                "stake": str(Balance(1_234_567_890_123, 31, "ז")),
                "emission": str(Balance(1_500_000_000, 31, "ז")),
                "incentive": 0.123,
                "dividends": 0.456,
            }
        ],
        records={},
        summary="1 uids",
    )
    meta_lines = capsys.readouterr().out.splitlines()
    metric_line = next(line for line in meta_lines if "emission" in line)
    assert "\u200e1,234.567890123ז\u200e  emission \u200e1.500000000ז\u200e" in metric_line


def test_subnet_list_isolates_rtl_symbol_and_stake_list_aligns_by_cell_width(capsys):
    out = output()
    out.subnet_list(
        "subnets",
        [
            {
                "netuid": 31,
                "state": "active",
                "pool_emission": "1.23%",
                "price": "0.004700000",
                "emission": "10.00",
                "flow": "+1.00",
                "burn": "0.10",
            }
        ],
        [],
    )
    subnet_lines = capsys.readouterr().out.splitlines()
    row = next(line for line in subnet_lines if "rec4ll" in line)
    assert "\u200e\u2068ז\u2069\u200e" in row

    out.stake_list(
        "stake",
        [
            {
                "wallet": "cold_a",
                "netuid": 31,
                "stake": Balance(1_234_567_890_123, 31, "ז"),
                "value": Balance(5_802_469_083, 0),
                "positions": [
                    {
                        "stake": Balance(1_234_567_890_123, 31, "ז"),
                        "value": Balance(5_802_469_083, 0),
                        "hotkey": ALICE_HOT,
                        "label": "val",
                        "named": True,
                        "identity": False,
                    }
                ],
            },
            {
                "wallet": "cold_b",
                "netuid": 5,
                "stake": Balance(1_234_567_890_123, 5, "ε"),
                "value": Balance(5_802_469_083, 0),
                "positions": [
                    {
                        "stake": Balance(1_234_567_890_123, 5, "ε"),
                        "value": Balance(5_802_469_083, 0),
                        "hotkey": ALICE_HOT,
                        "label": "val",
                        "named": True,
                        "identity": False,
                    }
                ],
            },
        ],
        [],
        Balance(11_604_938_166, 0),
    )
    stake_lines = capsys.readouterr().out.splitlines()
    leaf_a, leaf_b = (line for line in stake_lines if "val" in line)
    assert cell_len(leaf_a.split("val")[0]) == cell_len(leaf_b.split("val")[0])


def test_output_with_subnets_bounds_digits_sanitizes_names_and_url_re_blocks_controls():
    from bittensor.cli.output import _URL_RE

    out = Output(json_mode=False)
    out.update_subnet_names({1: "Evil\x1b[31m\nName"})
    assert out.with_subnets("netuid 1") == "netuid 1 (Evil\\x1b[31m\\nName)"
    huge = "netuid " + ("9" * 4301)
    assert out.with_subnets(huge) == huge
    assert out._linked_text(huge, "").plain == huge
    match = _URL_RE.search("https://example.com/ok\x07\x1b[31m")
    assert match is not None and match.group(0) == "https://example.com/ok"


def test_transaction_card_values_cannot_forge_rows(capsys):
    Output(json_mode=False).transaction_card(
        [("Transaction", [("remark", "hi\x1b[2K\r\n  dest      \u202e5Evil")])]
    )
    rendered = capsys.readouterr().out
    assert "remark  hi\\x1b[2K\\r\\n  dest      \\u202e5Evil" in rendered


def test_detail_values_cannot_clear_the_screen(capsys):
    Output(json_mode=False)._print_fields({"name": "\x1b[2Jhi\u202e\n"})
    assert "name  \\x1b[2Jhi\\u202e\\n" in capsys.readouterr().out
