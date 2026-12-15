"""Plain-language lending errors, the lending review card and the lending help.

A refused lending call prints a stable `LEND-E###` code, what happened, why, and
the `btcli` command to run next. Every `Lending` pallet error must have one, and
a code must never change meaning.
"""

from __future__ import annotations

import json
import re

import pytest
from typer.testing import CliRunner

from bittensor import wallets
from bittensor._generated.errors import ERRORS
from bittensor.cli import context as cli_context
from bittensor.cli.main import app
from bittensor.client import Client
from bittensor.error_descriptions import DESCRIPTIONS
from bittensor.error_descriptions.lending import (
    GUIDES,
    GUIDES_BY_CODE,
    LENDING_OP_GROUPS,
    lending_guide,
)
from bittensor.result import ChainError, chain_error_from_dispatch
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import BOB_HOT

LENDING_PALLET_INDEX = 35

# The code of every Lending error. A code is the error's index in the pallet's
# metadata; it is printed to users and searched for, so it must never change.
# A new variant adds a row; no row may change or go away.
PINNED_CODES = {
    "ShortingDisabled": "LEND-E000",
    "DissolutionInProgress": "LEND-E001",
    "SubnetNotInEmission": "LEND-E002",
    "PositionExists": "LEND-E003",
    "TooManyPositions": "LEND-E004",
    "NoPosition": "LEND-E005",
    "InvalidAmount": "LEND-E006",
    "AlphaSupplyCap": "LEND-E007",
    "SlippageExceeded": "LEND-E008",
    "BelowMinNotional": "LEND-E009",
    "ShortInterestCapExceeded": "LEND-E010",
    "CoverageNotMet": "LEND-E011",
    "InsufficientBalance": "LEND-E012",
    "CloseInsolvent": "LEND-E013",
    "InvalidParams": "LEND-E014",
    "Overflow": "LEND-E015",
    "LongingDisabled": "LEND-E016",
    "LongInterestCapExceeded": "LEND-E017",
    "InsufficientStake": "LEND-E018",
    "BuyLongingDisabled": "LEND-E019",
    "BuyBackUnderfilled": "LEND-E020",
    "StableSubnetNotAllowed": "LEND-E021",
}

# Words that belong in the technical details, not in what a user reads first.
JARGON = re.compile(r"Lending\.|_bps|\brao\b|extrinsic|storage|runtime|dispatch", re.I)

_WALLET = "lending-errors"


def _lending_errors() -> dict[int, str]:
    """Every `Lending` error in the generated metadata: index -> name."""
    errors = {
        index: info.name
        for (pallet_index, index), info in ERRORS.items()
        if info.pallet == "Lending"
    }
    assert errors, "the generated metadata has no Lending errors"
    assert {pallet for (pallet, _), info in ERRORS.items() if info.pallet == "Lending"} == {
        LENDING_PALLET_INDEX
    }
    return errors


# -- the guide table -----------------------------------------------------------


def test_every_lending_error_has_a_code_explanation_and_next_step():
    for index, name in _lending_errors().items():
        guide = GUIDES.get(name)
        assert guide is not None, f"Lending.{name} has no guide in error_descriptions/lending.py"
        assert guide.name == name
        assert guide.code == f"LEND-E{index:03d}", name
        assert guide.what.strip(), f"{name}: empty what"
        assert guide.why.strip(), f"{name}: empty why"
        assert guide.next.strip(), f"{name}: empty next step"
        assert "`btcli " in guide.next, f"{name}: the next step names no btcli command"


def test_guides_only_cover_lending_errors():
    assert set(GUIDES) == set(_lending_errors().values())


def test_codes_are_unique_and_stable():
    codes = [guide.code for guide in GUIDES.values()]
    assert len(codes) == len(set(codes))
    assert set(GUIDES_BY_CODE) == set(codes)
    assert {name: guide.code for name, guide in GUIDES.items()} == PINNED_CODES
    for code, guide in GUIDES_BY_CODE.items():
        assert re.fullmatch(r"LEND-E\d{3}", code)
        assert GUIDES[guide.name] is guide


def test_plain_text_has_no_jargon():
    for guide in GUIDES.values():
        assert not JARGON.search(guide.what), (guide.name, guide.what)
        assert not JARGON.search(guide.why), (guide.name, guide.why)


def test_next_step_fills_in_the_subnet_and_the_command_group():
    guide = GUIDES["PositionExists"]
    assert "btcli lending short close --netuid 7" in guide.next_step(netuid=7, group="short")
    generic = guide.next_step()
    assert "--netuid N" in generic and "short|borrow|long" in generic
    assert set(LENDING_OP_GROUPS.values()) == {"short", "borrow", "long"}


def test_the_technical_descriptions_still_cover_every_lending_error():
    # `DESCRIPTIONS` feeds `btcli explain`, the docs pages and codegen checks.
    for name in _lending_errors().values():
        assert DESCRIPTIONS.get(name), name


def test_shared_names_resolve_to_lending_only_when_they_come_from_lending():
    # `InsufficientBalance` and `Overflow` are declared by other pallets too.
    assert lending_guide("InsufficientBalance") is None
    assert lending_guide("InsufficientBalance", pallet="Balances") is None
    assert lending_guide("InsufficientBalance", pallet="Lending").code == "LEND-E012"
    assert lending_guide("InsufficientBalance", lending_call=True).code == "LEND-E012"
    assert lending_guide("Overflow", pallet="SubtensorModule") is None
    # A name only Lending declares needs no context.
    assert lending_guide("PositionExists").code == "LEND-E003"
    assert lending_guide("SettingWeightsTooFast", lending_call=True) is None
    assert lending_guide(None) is None


def test_dispatch_errors_carry_their_pallet_and_guide():
    error = chain_error_from_dispatch({"Module": {"index": LENDING_PALLET_INDEX, "error": "0x0c"}})
    assert (error.name, error.pallet) == ("InsufficientBalance", "Lending")
    assert error.lending_guide().code == "LEND-E012"
    payload = error.to_dict()
    # The existing keys keep their meaning; the guide is additive.
    assert payload["name"] == "InsufficientBalance"
    assert payload["code"] == "insufficient_balance"
    assert payload["guide"]["code"] == "LEND-E012"
    assert "guide" not in ChainError("x", "InsufficientBalance").to_dict()


# -- the CLI ---------------------------------------------------------------------


@pytest.fixture(scope="module")
def wallet_dir(tmp_path_factory) -> str:
    path = str(tmp_path_factory.mktemp("wallets"))
    wallets.create(name=_WALLET, hotkey="default", path=path, use_password=False)
    return path


@pytest.fixture()
def substrate(tmp_path, monkeypatch, wallet_dir) -> FakeSubstrate:
    for var, filename in [
        ("BTCLI_CONFIG", "btcli.json"),
        ("BTCLI_PROXIES_PATH", "proxies.json"),
        ("BTCLI_ADDRESSES_PATH", "addresses.json"),
        ("BTCLI_MULTISIGS_PATH", "multisigs.json"),
        ("BTCLI_MULTISIG_CACHE", "multisig_cache.json"),
        ("BTCLI_SUBNET_NAMES_CACHE", "subnet_names.json"),
        ("BTCLI_TOKEN_SYMBOLS_CACHE", "token_symbols.json"),
    ]:
        monkeypatch.setenv(var, str(tmp_path / filename))
    monkeypatch.setenv("BT_WALLET_PATH", wallet_dir)
    monkeypatch.setenv("BT_WALLET", _WALLET)
    for var in ("NO_COLOR", "FORCE_COLOR", "COLORTERM", "TTY_COMPATIBLE"):
        monkeypatch.delenv(var, raising=False)
    monkeypatch.setenv("COLUMNS", "200")
    fake = FakeSubstrate()
    fake.seed_default("System", "Account", {"data": {"free": 100 * 10**9, "reserved": 0}})
    fake.seed_runtime(
        "StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid", {"stake": 10 * 10**9}
    )
    monkeypatch.setattr(
        cli_context, "Client", lambda network, **kwargs: Client(network, substrate=fake)
    )
    return fake


def _refuse(fake: FakeSubstrate, quote: str, index: int) -> None:
    fake.seed_runtime(
        "LendingRuntimeApi",
        quote,
        {"Err": {"Module": {"index": LENDING_PALLET_INDEX, "error": [index, 0, 0, 0]}}},
    )


def _invoke(*args: str):
    return CliRunner().invoke(app, list(args), prog_name="btcli")


SHORT_OPEN = ("lending", "short", "open", "--netuid", "7", "--alpha", "1")


def test_a_refused_open_prints_the_code_the_explanation_and_the_next_step(substrate):
    _refuse(substrate, "quote_open_short", 3)
    result = _invoke(*SHORT_OPEN)
    assert result.exit_code == 1, result.output
    out = result.output
    assert "error[LEND-E003]: You already have this kind of position on this subnet." in out
    assert "why: A wallet can hold at most one short, one borrow and one long" in out
    assert "next: See it with `btcli lending show --netuid 7`." in out
    assert "`btcli lending short close --netuid 7`" in out
    assert "PositionExists" in out
    assert "btcli explain LEND-E003" in out
    # It stops before the review card and before any signature.
    assert "Open short" not in out
    assert "signing as" not in out
    # Technical detail only with --verbose.
    assert "detail:" not in out
    assert "Lending.Positions" not in out


def test_verbose_adds_the_technical_details(substrate):
    _refuse(substrate, "quote_open_short", 3)
    result = _invoke(*SHORT_OPEN, "-v")
    assert result.exit_code == 1, result.output
    assert "error[LEND-E003]" in result.output
    assert "detail:" in result.output
    assert "Lending.Positions" in result.output


def test_a_refused_borrow_open_names_the_borrow_commands(substrate):
    _refuse(substrate, "quote_open_long", 18)
    result = _invoke(
        "lending", "borrow", "open", "--netuid", "3", "--tao", "1", "--hotkey", BOB_HOT
    )
    assert result.exit_code == 1, result.output
    assert "error[LEND-E018]" in result.output
    assert "InsufficientStake" in result.output
    assert "`btcli stake list`" in result.output
    assert "Open long" not in result.output


def test_a_refused_long_open_stops_before_the_review(substrate):
    _refuse(substrate, "quote_open_buy_long", 3)
    result = _invoke("lending", "long", "open", "--netuid", "2", "--tao", "1", "--hotkey", BOB_HOT)
    assert result.exit_code == 1, result.output
    assert "error[LEND-E003]" in result.output
    assert "`btcli lending long close --netuid 2`" in result.output
    assert "Open buy long" not in result.output


def test_a_refused_close_stops_before_the_review(substrate):
    _refuse(substrate, "quote_close_long", 5)
    result = _invoke("lending", "borrow", "close", "--netuid", "4")
    assert result.exit_code == 1, result.output
    assert (
        "error[LEND-E005]: You have no open position of this kind on this subnet." in result.output
    )
    assert "`btcli lending show --netuid 4`" in result.output
    assert "Close long" not in result.output


def test_a_shared_error_name_from_a_lending_command_is_the_lending_error(substrate):
    _refuse(substrate, "quote_open_short", 12)
    result = _invoke(*SHORT_OPEN)
    assert result.exit_code == 1, result.output
    assert "error[LEND-E012]: Your wallet does not have enough free TAO for this." in result.output
    assert "`btcli wallet balance`" in result.output


def test_json_keeps_its_keys_and_adds_the_guide(substrate):
    _refuse(substrate, "quote_open_short", 3)
    result = _invoke("--json", *SHORT_OPEN)
    assert result.exit_code == 1, result.output
    payload = json.loads(result.output[result.output.index("{") :])
    assert payload["name"] == "PositionExists"
    assert payload["code"] == "already_exists"
    assert {"message", "remediation", "description", "docs_url"} <= set(payload)
    assert payload["guide"] == GUIDES["PositionExists"].to_dict(netuid=7, group="short")


def test_piped_output_has_no_ansi(substrate):
    _refuse(substrate, "quote_open_short", 3)
    result = _invoke(*SHORT_OPEN)
    assert "error[LEND-E003]" in result.output
    assert "\x1b[" not in result.output


def test_a_forced_color_terminal_gets_color(substrate, monkeypatch):
    monkeypatch.setenv("FORCE_COLOR", "1")
    monkeypatch.setenv("COLORTERM", "truecolor")
    _refuse(substrate, "quote_open_short", 3)
    result = _invoke(*SHORT_OPEN)
    assert "\x1b[" in result.output
    assert "38;2;" in result.output  # the error label's color


def test_no_color_removes_the_color_on_a_terminal(substrate, monkeypatch):
    monkeypatch.setenv("FORCE_COLOR", "1")
    monkeypatch.setenv("COLORTERM", "truecolor")
    monkeypatch.setenv("NO_COLOR", "1")
    _refuse(substrate, "quote_open_short", 3)
    result = _invoke(*SHORT_OPEN)
    assert "LEND-E003" in result.output
    assert "38;2;" not in result.output
    assert "38;5;" not in result.output
    # Without color the commands keep their backticks.
    assert "`btcli lending short close --netuid 7`" in result.output


def test_explain_accepts_a_lending_code(substrate):
    for query in ("LEND-E003", "lend-e003"):
        result = _invoke("explain", query)
        assert result.exit_code == 0, result.output
        assert "error[LEND-E003]: Lending.PositionExists" in result.output
        assert "You already have this kind of position on this subnet." in result.output
        assert "What to do next:" in result.output
        assert "Technical details:" in result.output


def test_explain_by_name_shows_the_guide_and_json_adds_it(substrate):
    result = _invoke("explain", "ShortingDisabled")
    assert result.exit_code == 0, result.output
    assert "error[LEND-E000]: Lending.ShortingDisabled" in result.output
    data = json.loads(_invoke("--json", "explain", "LEND-E000").output)
    assert data["pallet"] == "Lending"
    assert data["code"] == "disabled"
    assert data["guide"]["code"] == "LEND-E000"


def test_explain_of_a_shared_name_guides_only_the_lending_entry(substrate):
    data = json.loads(_invoke("--json", "explain", "InsufficientBalance").output)
    guided = {entry["pallet"] for entry in data if "guide" in entry}
    assert guided == {"Lending"}
    assert len(data) > 1


def test_show_explains_a_close_that_is_not_possible(substrate):
    now = substrate.block
    borrow = {
        "netuid": 1,
        "position": {
            "hotkey": BOB_HOT,
            "lifted_tao": 10**9,
            "lifted_alpha": 10**9,
            "collateral": 525 * 10**6,
            "opened_at": now - 100,
            "charge_by": now + 1_500,
        },
        "sale_value": 5 * 10**8,
        "rate_bps": 2_000,
        "ends_from": now + 50_000,
        "ends_by": now + 57_200,
    }
    substrate.seed_runtime("LendingRuntimeApi", "position", None)
    substrate.seed_runtime("LendingRuntimeApi", "long_position", borrow)
    substrate.seed_runtime("LendingRuntimeApi", "buy_long_position", None)
    _refuse(substrate, "quote_close_long", 13)
    result = _invoke("lending", "show", "--netuid", "1")
    assert result.exit_code == 0, result.output
    assert "not possible (LEND-E013 CloseInsolvent): This position cannot be closed now" in (
        result.output
    )
    # The JSON keeps the chain's name.
    data = json.loads(_invoke("--json", "lending", "show", "--netuid", "1").output)
    assert data["borrow"]["close"] == {"error": "CloseInsolvent"}


# -- the review card ---------------------------------------------------------------


def test_the_short_review_says_what_happens_and_how_long(substrate):
    result = _invoke(*SHORT_OPEN)
    # Non-interactive without --yes: the review prints, then the command refuses.
    assert "refusing to submit without confirmation" in result.output
    out = result.output
    assert "what happens" in out
    assert "the chain mints 1.000000000α₇ and sells it into the pool" in out
    assert "you lock" in out and "τ3.250000000 of collateral" in out
    assert "least accepted" in out
    assert "longest duration" in out and "50,400 blocks (about 7d)" in out
    assert "interest charged" in out and "1,800 blocks (about 6h)" in out
    assert "at most 200.00% a year" in out
    assert "estimated fee" in out
    assert "signing as" in out


def test_the_long_review_says_what_happens_and_the_question_has_no_none(substrate):
    result = _invoke("lending", "long", "open", "--netuid", "1", "--tao", "1", "--hotkey", BOB_HOT)
    out = result.output
    assert "refusing to submit without confirmation" in out
    assert "what happens" in out
    assert "the pool lends τ1.000000000, which buys about 0.900000000α₁" in out
    assert "longest duration" in out
    assert "None" not in out
    assert "against the stake the cover needs on" in out


def test_the_borrow_question_has_no_none(substrate):
    result = _invoke(
        "lending", "borrow", "open", "--netuid", "1", "--tao", "1", "--hotkey", BOB_HOT
    )
    assert "refusing to submit without confirmation" in result.output
    assert "None" not in result.output
    assert "receive τ1.000000000 in your free balance now" in result.output


def test_the_close_short_review_says_what_happens(substrate):
    result = _invoke("lending", "short", "close", "--netuid", "1")
    assert "refusing to submit without confirmation" in result.output
    assert "buys back the alpha the short owes" in result.output


def test_the_close_short_review_shows_the_default_price_limit(substrate):
    result = _invoke("lending", "short", "close", "--netuid", "1")
    plain = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", result.output)
    assert "most accepted" in plain
    assert "τ1.050000000" in plain
    assert "5.00% above the quote" in plain
    assert "the default" in plain
    assert "change with --rate-tolerance" in plain


def test_the_close_short_review_labels_an_explicit_price_limit(substrate):
    result = _invoke("lending", "short", "close", "--netuid", "1", "--rate-tolerance", "0.05")
    plain = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", result.output)
    assert "5.00% above the quote" in plain
    assert "set with --rate-tolerance" in plain
    assert "the default" not in plain


@pytest.mark.parametrize(
    ("args", "expected_max_tao_in"),
    [
        ((), 1_050_000_002),
        (("--rate-tolerance", "0.1"), 1_100_000_002),
        (("--rate-tolerance", "0.02"), 1_020_000_002),
    ],
    ids=["default-5-percent", "override-10-percent", "override-2-percent"],
)
def test_close_short_submits_the_quoted_cost_plus_the_price_limit(
    substrate, args, expected_max_tao_in
):
    substrate.seed_runtime(
        "LendingRuntimeApi",
        "quote_close_short",
        {"Ok": {"interest": 0, "cost": 1_000_000_001, "refund": 3 * 10**9}},
    )
    result = _invoke(
        "--yes", "--no-mev-shield", "lending", "short", "close", "--netuid", "1", *args
    )
    assert result.exit_code == 0, result.output
    assert len(substrate.submissions) == 1
    call, _signer, _options = substrate.submissions[0]
    pallet, function, params = call
    assert (pallet, function) == ("Lending", "close_short")
    assert params["max_tao_in"] == expected_max_tao_in


# -- help ----------------------------------------------------------------------------


def test_close_short_help_states_the_default_and_how_to_override_it(substrate):
    result = _invoke("lending", "short", "close", "--help")
    plain = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", result.output)
    # Drop the help-table borders and padding before matching across wrapped lines.
    plain = "\n".join(line.strip().strip("│").strip() for line in plain.splitlines())
    plain = re.sub(r"\s+", " ", plain)
    assert result.exit_code == 0, plain
    assert re.search(
        r"--rate-tolerance\s+FLOAT\s+"
        r"Maximum buy-back TAO is the quoted cost × \(1 \+ this fraction\)\.\s+"
        r"The default is 0\.05: quoted cost × 1\.05 \(5% above the quote\)\.\s+"
        r"Set --rate-tolerance to override the default\.",
        plain,
    ), plain


LENDING_COMMANDS = [
    ("market",),
    ("params",),
    ("positions",),
    ("show",),
    ("short",),
    ("short", "open"),
    ("short", "close"),
    ("borrow",),
    ("borrow", "open"),
    ("borrow", "close"),
    ("long",),
    ("long", "open"),
    ("long", "close"),
    ("set-shorting-enabled",),
    ("set-longing-enabled",),
    ("set-buy-longing-enabled",),
    ("set-short-params",),
    ("set-long-params",),
    ("set-lending-params",),
]


@pytest.mark.parametrize("command", LENDING_COMMANDS, ids=" ".join)
def test_every_lending_command_has_examples(command, monkeypatch):
    monkeypatch.setenv("COLUMNS", "200")
    result = _invoke("lending", *command, "--help")
    assert result.exit_code == 0, result.output
    assert "Examples:" in result.output
    examples = [line for line in result.output.splitlines() if "btcli " in line]
    assert len(examples) >= 1, result.output


def test_call_help_points_at_the_technical_description(monkeypatch):
    monkeypatch.setenv("COLUMNS", "200")
    result = _invoke("lending", "short", "open", "--help")
    plain = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", result.output)
    assert re.search(r"Technical details:\s+btcli tx open-short --help", plain)
    assert "btcli lending short open --netuid 1 --alpha 10" in plain
    # The group listing keeps the one-line summaries.
    listing = _invoke("lending", "short", "--help").output
    assert "Open a short on a subnet's alpha: name the alpha to sell." in listing
