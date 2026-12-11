"""`btcli stake remove --all`: bulk sweep across local wallets or all positions.

Without `--all-positions` or `--all-wallets`, `stake remove --all` keeps the
generated single-position behavior (prompting or refusing missing `--hotkey` /
`--netuid`). Passing `--all --all-positions -w NAME` sweeps every eligible
position of that wallet; passing `--all --all-wallets` sweeps every local
wallet on disk. Positions worth under τ0.05 stay put unless `--include-small`
(then only those under τ0.0001); `--exclude` keeps named wallets out, matched
by coldkey, and rejects empty or blank exclusion arguments. Stake the chain
would not release stays put.
"""

from __future__ import annotations

import json
import re
import shutil
from types import SimpleNamespace

import pytest
import typer
from typer.testing import CliRunner

import bittensor.cli.context as cli_context
import bittensor.cli.stake_sweep as sweep_module
from bittensor import config, wallets
from bittensor.balance import Balance
from bittensor.cli.main import app
from bittensor.cli.output import Output, _bidi_isolate
from bittensor.cli.stake_exit import _StakeExitBatch
from bittensor.client import Client
from bittensor.intents import Batch, RemoveStake
from bittensor.intents._money import ALL
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE_HOT, BOB_HOT

runner = CliRunner()
WALLETS = ("cold_a", "cold_b", "cold_c")
# TAO per alpha on each subnet (netuid 0 is TAO itself).
PRICES = {0: 1.0, 5: 0.012, 31: 0.0047, 80: 0.0136}

_ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
_BOX = re.compile("[─-╿]")


def plain(text: str) -> str:
    """Terminal output as running prose: no styling, box borders or wrapping."""
    return " ".join(_BOX.sub(" ", _ANSI.sub("", text)).split())


@pytest.fixture(scope="module")
def wallet_dir(tmp_path_factory) -> str:
    path = tmp_path_factory.mktemp("wallets")
    for name in WALLETS:
        wallets.create(name=name, hotkey="default", path=str(path), use_password=False)
    # A second directory holding cold_b's coldkey: an alias, not another wallet.
    shutil.copytree(path / "cold_b", path / "cold_b_copy")
    return str(path)


def coldkey(wallet_dir: str, name: str) -> str:
    return wallets.open_wallet(name, path=wallet_dir).coldkeypub.ss58_address


def hotkey(wallet_dir: str, name: str) -> str:
    return wallets.open_wallet(name, hotkey="default", path=wallet_dir).hotkey.ss58_address


@pytest.fixture()
def fake(tmp_path, monkeypatch, wallet_dir) -> FakeSubstrate:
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
    monkeypatch.delenv("BT_WALLET", raising=False)
    substrate = FakeSubstrate()

    def make_client(network, **kwargs):
        return Client(network, substrate=substrate)

    monkeypatch.setattr(cli_context, "Client", make_client)
    return substrate


@pytest.fixture()
def reads() -> list:
    """One entry per stake read, so a test can tell that nothing was read."""
    return []


@pytest.fixture()
def positions(fake, monkeypatch, wallet_dir, reads):
    """Stake per coldkey: {coldkey: [(hotkey, netuid, alpha)]}; editable per test."""
    book = {
        coldkey(wallet_dir, "cold_a"): [(ALICE_HOT, 31, 1234.56789)],  # τ5.80
        coldkey(wallet_dir, "cold_b"): [
            (hotkey(wallet_dir, "cold_b"), 5, 30.0),  # τ0.36
            (BOB_HOT, 80, 9.5),  # τ0.129
            (ALICE_HOT, 0, 0.25),  # τ0.25 (root)
        ],
        coldkey(wallet_dir, "cold_c"): [(hotkey(wallet_dir, "cold_c"), 80, 12.5)],  # τ0.17
    }
    lock_stake(fake, book, {})

    async def fake_valuations(client, wanted):
        reads.append(wanted)

        def value(stake):
            return Balance(int(stake.rao * PRICES[stake.netuid]), 0)

        valuations = {}
        for _, ss58 in wanted:
            held = [
                SimpleNamespace(hotkey=hk, netuid=n, stake=Balance(int(alpha * 1e9), n))
                for hk, n, alpha in book.get(ss58, [])
            ]
            valuations[ss58] = SimpleNamespace(positions=held, spot_value=value, block=100)
        return {}, valuations

    monkeypatch.setattr(sweep_module, "fetch_coldkey_balances_and_valuations", fake_valuations)
    return book


@pytest.fixture()
def submits(monkeypatch):
    """Record every submission instead of executing it. Wallets named in
    ``decline`` / ``stop`` raise Exit(1) / Exit(130) before anything is sent,
    those in ``fail`` raise Exit(1) after it was, and those in ``fail_after``
    raise Exit(1) once their unstake already succeeded."""
    record = SimpleNamespace(calls=[], decline=set(), stop=set(), fail=set(), fail_after=set())

    def submit(self, intent, **kwargs):
        name = self.wallet_name
        record.calls.append(
            SimpleNamespace(
                wallet=name,
                wallet_given=self.wallet_given,
                proxy_for=self.proxy_for,
                intent=intent,
                kwargs=kwargs,
                dry_run=self.dry_run,
            )
        )
        if name in record.stop:
            raise typer.Exit(130)
        if name in record.decline:
            raise typer.Exit(1)
        if self.dry_run:
            return None
        if before_submit := kwargs.get("before_submit"):
            before_submit()
        if name in record.fail:
            raise typer.Exit(1)
        result = SimpleNamespace(success=True)
        if on_result := kwargs.get("on_result"):
            on_result(result)
        if name in record.fail_after:
            raise typer.Exit(1)
        return result

    monkeypatch.setattr(cli_context.AppContext, "submit", submit)
    return record


def invoke(*args: str, **kwargs):
    return runner.invoke(app, list(args), **kwargs)


def children_of(intent) -> list[RemoveStake]:
    return intent._children if isinstance(intent, Batch) else [intent]


def exits_of(intent) -> list[tuple[str, int]]:
    return [(child.hotkey_ss58, child.netuid) for child in children_of(intent)]


def exits_by_wallet(submits) -> dict[str, list[tuple[str, int]]]:
    return {call.wallet: exits_of(call.intent) for call in submits.calls}


def lock_stake(fake, positions, locks: dict[tuple[str, int], float]) -> None:
    """Answer the runtime's free/locked split: ``available = total - locked``."""

    def availability(params):
        coldkeys, netuids = params
        split: dict = {}
        for owner in coldkeys:
            split[owner] = {}
            for netuid in netuids:
                total = sum(
                    int(alpha * 1e9) for _, n, alpha in positions.get(owner, []) if n == netuid
                )
                locked = int(locks.get((owner, netuid), 0) * 1e9)
                if total or locked:
                    split[owner][netuid] = {
                        "total": total,
                        "locked": locked,
                        "available": max(total - locked, 0),
                    }
        return split

    fake.seed_runtime("StakeInfoRuntimeApi", "get_stake_availability_for_coldkeys", availability)


def seed_live_stake(fake, positions) -> dict[tuple[str, str, int], int]:
    """Seed what a real submission reads; returns {(hotkey, coldkey, netuid): rao}."""
    staked = {
        (hk, owner, n): int(alpha * 1e9)
        for owner, held in positions.items()
        for hk, n, alpha in held
    }

    def stake_info(params):
        hk, owner, n = params[0], params[1], int(params[2])
        return {"stake": staked.get((hk, owner, n), 0)}

    fake.seed_runtime("StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid", stake_info)
    fake.seed_runtime("SwapRuntimeApi", "current_alpha_price", 12_000_000)
    fake.seed_default("System", "Account", {"data": {"free": 10**12, "reserved": 0, "frozen": 0}})
    fake.seed("AdminUtils", "HashedAccountsEnabled", [], False)
    return staked


def call_names(call) -> list[str]:
    """The call and everything nested in it, depth first."""
    module, function, params = call
    nested = [name for inner in params.get("calls", []) for name in call_names(inner)]
    return [f"{module}.{function}", *nested]


# -- explicit consent for bulk scope ------------------------------------------


@pytest.mark.parametrize(
    "args",
    [
        ["--yes", "stake", "remove", "--all"],
        ["--yes", "-w", "cold_a", "stake", "remove", "--all"],
        ["--yes", "stake", "remove", "--all", "-w", "cold_a"],
    ],
    ids=["bare", "root-wallet", "subcommand-wallet"],
)
def test_bare_all_without_bulk_scope_flag_preserves_missing_selector_error(
    fake, positions, submits, reads, args
):
    """Omitting --hotkey/--netuid never implicitly authorizes a bulk sweep."""
    result = invoke(*args)
    assert result.exit_code == 2
    assert "missing required option: --netuid" in plain(result.output)
    assert not submits.calls and not reads


def test_all_positions_requires_an_explicit_wallet(fake, positions, submits, reads):
    result = invoke("--yes", "stake", "remove", "--all", "--all-positions")
    assert result.exit_code == 2
    output = plain(result.output)
    assert "--all-positions requires a wallet" in output
    assert "--all-wallets" in output
    assert not submits.calls and not reads


@pytest.mark.parametrize(
    "args",
    [
        ["--yes", "stake", "remove", "--all-wallets"],
        ["--yes", "stake", "remove", "--all-positions", "-w", "cold_a"],
    ],
    ids=["all-wallets", "all-positions"],
)
def test_bulk_scope_flags_require_all(fake, positions, submits, reads, args):
    result = invoke(*args)
    assert result.exit_code == 2
    assert "requires --all" in plain(result.output)
    assert not submits.calls and not reads


@pytest.mark.parametrize("bt_wallet", [None, "cold_c"], ids=["no-env", "with-bt-wallet"])
def test_conflicting_bulk_scope_flags_are_rejected(
    fake, positions, submits, reads, monkeypatch, bt_wallet
):
    if bt_wallet is not None:
        monkeypatch.setenv("BT_WALLET", bt_wallet)
    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "--all-wallets")
    assert result.exit_code == 2
    assert "--all-positions and --all-wallets are mutually exclusive" in plain(result.output)
    assert not submits.calls and not reads


@pytest.mark.parametrize(
    "args",
    [
        ["--yes", "-w", "cold_a", "stake", "remove", "--all", "--all-wallets"],
        ["--yes", "stake", "remove", "--all", "--all-wallets", "-w", "cold_a"],
    ],
    ids=["root-wallet-flag", "subcommand-wallet-flag"],
)
def test_all_wallets_rejects_explicit_wallet_flag(fake, positions, submits, reads, args):
    result = invoke(*args)
    assert result.exit_code == 2
    assert "pass -w with --all-positions, or --all-wallets without -w" in plain(result.output)
    assert not submits.calls and not reads


def test_all_wallets_overrides_bt_wallet_env(fake, positions, submits, monkeypatch):
    monkeypatch.setenv("BT_WALLET", "cold_c")
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    assert "WARNING: ALL WALLETS" in plain(result.output)


@pytest.mark.parametrize(
    "flags",
    [
        ["--all-wallets", "--netuid", "80"],
        ["--all-wallets", "--hotkey", BOB_HOT],
        ["--all-positions", "-w", "cold_b", "--netuid", "80"],
        ["--all-positions", "-w", "cold_b", "--hotkey", BOB_HOT],
    ],
    ids=["wallets-netuid", "wallets-hotkey", "positions-netuid", "positions-hotkey"],
)
def test_bulk_scope_flags_cannot_combine_with_position_selectors(
    fake, positions, submits, reads, flags
):
    result = invoke("--yes", "stake", "remove", "--all", *flags)
    assert result.exit_code == 2
    assert "cannot be combined with --hotkey or --netuid" in plain(result.output)
    assert not submits.calls and not reads


def test_exclude_requires_all_wallets(fake, positions, submits, reads):
    result = invoke(
        "--yes",
        "stake",
        "remove",
        "--all",
        "--all-positions",
        "-w",
        "cold_b",
        "--exclude",
        "cold_a",
    )
    assert result.exit_code == 2
    assert "--exclude only applies with --all-wallets" in plain(result.output)
    assert not submits.calls and not reads


# -- what is swept ------------------------------------------------------------


def test_every_wallet_exits_in_its_own_transaction(fake, positions, submits, wallet_dir):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    for call in submits.calls:
        assert call.wallet_given is True
        assert call.kwargs["proxy_for"] == "self"  # never a configured default proxy
        assert call.proxy_for == "self"  # nor for a follow-up such as the root claim offer
    cold_a, cold_b, cold_c = submits.calls
    assert isinstance(cold_a.intent, RemoveStake)
    assert exits_of(cold_a.intent) == [(ALICE_HOT, 31)]
    assert isinstance(cold_b.intent, Batch)
    # Largest value first within a wallet: τ0.36 on 5, τ0.25 on root, τ0.129 on 80.
    assert exits_of(cold_b.intent) == [
        (hotkey(wallet_dir, "cold_b"), 5),
        (ALICE_HOT, 0),
        (BOB_HOT, 80),
    ]
    assert exits_of(cold_c.intent) == [(hotkey(wallet_dir, "cold_c"), 80)]
    for call in submits.calls:
        for child in children_of(call.intent):
            assert child.amount_alpha == ALL
            assert child.slippage_protection is True
            assert child.rate_tolerance == pytest.approx(0.05)
    assert "unstaked: cold_a, cold_b, cold_c" in result.output


def test_plan_lists_each_position_with_its_symbol_last(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    plan = [line for line in result.output.splitlines() if line.lstrip().startswith(WALLETS)]
    assert len(plan) == 5
    cold_a = next(line for line in plan if line.lstrip().startswith("cold_a"))
    assert "1,234.567890000" in cold_a and "5.802469" in cold_a
    assert "5 positions in 3 wallets" in result.output


def test_plan_isolates_a_right_to_left_symbol(fake, positions, submits):
    config.save_token_symbols("finney", {31: "ש"})
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    cold_a = next(line for line in result.output.splitlines() if line.startswith("  cold_a"))
    assert cold_a.rstrip().endswith(_bidi_isolate("ש"))


def test_plan_sanitizes_bidi_controls_in_subnet_names(fake, positions, submits):
    config.save_subnet_names("finney", {31: "bad\u202ename"})
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    cold_a = next(line for line in result.output.splitlines() if line.startswith("  cold_a"))
    assert "\u202e" not in cold_a
    assert "bad\\u202ename" in cold_a


def test_small_positions_need_include_small(fake, positions, submits, wallet_dir):
    cold_b = coldkey(wallet_dir, "cold_b")
    positions[cold_b].append((BOB_HOT, 5, 1.0))  # worth τ0.012: under τ0.05
    positions[cold_b].append((ALICE_HOT, 5, 0.004))  # worth τ0.000048: under one fee

    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert (BOB_HOT, 5) not in exits_by_wallet(submits)["cold_b"]
    assert "leaving 2 position(s) worth under τ0.05 alone" in result.output
    assert "add --include-small" in result.output

    submits.calls.clear()
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--include-small")
    assert result.exit_code == 0, result.output
    assert (BOB_HOT, 5) in exits_by_wallet(submits)["cold_b"]
    assert (ALICE_HOT, 5) not in exits_by_wallet(submits)["cold_b"]
    assert "leaving 1 position(s) worth under τ0.0001 alone (the fee would eat them)" in (
        result.output
    )


def test_exclude_keeps_wallets_out_by_coldkey(fake, positions, submits):
    result = invoke(
        "--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "cold_a,cold_c"
    )
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_b"]
    assert "leaving 2 position(s) in excluded wallet(s) cold_a, cold_c alone" in result.output

    # Excluding the alias directory excludes the coldkey, so cold_b is out too.
    submits.calls.clear()
    result = invoke(
        "--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "cold_b_copy"
    )
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_a", "cold_c"]


@pytest.mark.parametrize(
    "exclude_flags",
    [
        ["--exclude", ""],
        ["--exclude", "   "],
        ["--exclude", ","],
        ["--exclude", " , , "],
        ["--exclude", "cold_a,"],
        ["--exclude", ",cold_a"],
        ["--exclude", "cold_a,,cold_c"],
        ["--exclude", "cold_a", "--exclude", ""],
    ],
    ids=[
        "empty",
        "spaces",
        "single-comma",
        "spaced-commas",
        "trailing-comma",
        "leading-comma",
        "double-comma",
        "repeated-empty",
    ],
)
def test_empty_or_blank_exclude_is_rejected(fake, positions, submits, reads, exclude_flags):
    """An empty or comma-only --exclude (e.g. unset env var) never degrades to
    an empty denylist."""
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", *exclude_flags)
    assert result.exit_code == 2
    assert "--exclude requires a non-empty wallet name" in plain(result.output)
    assert not submits.calls and not reads


def test_empty_exclude_honours_trailing_json(fake, positions, submits, reads):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "", "--json")
    assert result.exit_code == 2
    assert "non-empty wallet name" in json.loads(result.stderr)["error"]
    assert not submits.calls and not reads


def test_a_shared_coldkey_is_swept_once(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls].count("cold_b") == 1
    assert "cold_b_copy" not in [call.wallet for call in submits.calls]


def test_a_shared_coldkey_is_swept_through_the_directory_that_can_sign(
    fake, positions, submits, wallet_dir, tmp_path, monkeypatch
):
    # "alias" sorts before "cold_b" but holds only the public key.
    path = tmp_path / "wallets"
    shutil.copytree(wallet_dir, path)
    shutil.copytree(path / "cold_b", path / "alias")
    (path / "alias" / "coldkey").unlink()
    monkeypatch.setenv("BT_WALLET_PATH", str(path))

    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")

    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)


def test_a_watch_only_wallet_is_previewed_but_never_submitted(
    fake, positions, submits, wallet_dir, tmp_path, monkeypatch
):
    path = tmp_path / "wallets"
    shutil.copytree(wallet_dir, path)
    (path / "cold_a" / "coldkey").unlink()
    monkeypatch.setenv("BT_WALLET_PATH", str(path))

    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_b", "cold_c"]
    assert "leaving 1 position(s) in watch-only wallet(s) cold_a alone" in plain(result.output)

    submits.calls.clear()
    result = invoke("--dry-run", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)

    submits.calls.clear()
    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_a")
    assert result.exit_code == 2
    assert "wallet 'cold_a' has no coldkey to sign with" in plain(result.output)
    assert not submits.calls


def test_unknown_exclude_name_is_an_error(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "nope")
    assert result.exit_code == 2
    assert "no wallet named 'nope'" in result.output
    assert not submits.calls


def test_wallet_flag_sweeps_only_that_wallet(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_c")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_c"]


def test_nothing_to_unstake(fake, positions, submits):
    positions.clear()
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert "nothing to unstake worth τ0.05 or more" in result.output
    assert not submits.calls


# -- the scope warning --------------------------------------------------------


def test_an_all_wallets_sweep_warns_all_wallets_and_all_subnets(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    output = plain(result.output)
    assert "WARNING: ALL WALLETS" in output and "every wallet on disk" in output
    assert "WARNING: ALL SUBNETS" in output and "every subnet" in output


@pytest.mark.parametrize("by_env", [False, True])
def test_a_named_wallet_warns_all_subnets_only(fake, positions, submits, monkeypatch, by_env):
    if by_env:
        monkeypatch.setenv("BT_WALLET", "cold_c")
        result = invoke("--yes", "stake", "remove", "--all", "--all-positions")
    else:
        result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_c")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_c"]
    assert "ALL WALLETS" not in result.output
    assert "WARNING: ALL SUBNETS" in plain(result.output)


def test_the_scope_warning_names_what_is_excluded(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "cold_a")
    assert result.exit_code == 0, result.output
    assert re.search(r"WARNING: ALL WALLETS.*2 wallets, not cold_a", plain(result.output))


def test_the_scope_warning_is_bold_red(fake, positions, submits, monkeypatch):
    monkeypatch.setenv("TERM", "xterm-256color")
    monkeypatch.setenv("FORCE_COLOR", "1")
    monkeypatch.setenv("COLORTERM", "truecolor")
    monkeypatch.delenv("NO_COLOR", raising=False)
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    bold_red = "\x1b[1;38;2;204;102;102m"
    assert f"{bold_red}WARNING: ALL WALLETS" in result.output
    assert f"{bold_red}WARNING: ALL SUBNETS" in result.output


def test_the_scope_warning_comes_before_the_first_confirmation(
    fake, positions, submits, monkeypatch
):
    order: list[str] = []
    warn = Output.alert
    submit = cli_context.AppContext.submit

    def spy_warn(self, text):
        order.append("warning")
        warn(self, text)

    def spy_submit(self, intent, **kwargs):
        order.append("submit")
        return submit(self, intent, **kwargs)

    monkeypatch.setattr(Output, "alert", spy_warn)
    monkeypatch.setattr(cli_context.AppContext, "submit", spy_submit)
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert order == ["warning", "warning", "submit", "submit", "submit"]


def test_quiet_keeps_the_scope_warning(fake, positions, submits):
    """--quiet still prompts on a terminal, so it must not hide what is at stake."""
    result = invoke("--quiet", "--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert "WARNING: ALL WALLETS" in result.output
    assert "WARNING: ALL SUBNETS" in result.output


def test_a_single_position_exit_has_no_scope_warning(fake, positions, submits):
    result = invoke(
        "--yes", "-w", "cold_b", "stake", "remove", "--hotkey", BOB_HOT, "--netuid", "80", "--all"
    )
    assert result.exit_code == 0, result.output
    assert "WARNING" not in result.output


# -- who signs ----------------------------------------------------------------


def save_multisig(name: str, *signatories: str) -> None:
    config.add_multisig({"name": name, "threshold": 2, "signatories": list(signatories)})


def test_a_wallet_named_like_a_saved_multisig_is_refused(
    fake, positions, submits, reads, wallet_dir
):
    save_multisig("cold_a", coldkey(wallet_dir, "cold_b"), coldkey(wallet_dir, "cold_c"))

    for scope, is_all_wallets in (
        (["--all-wallets"], True),
        (["--all-positions", "-w", "cold_a"], False),
    ):
        result = invoke("--yes", "stake", "remove", "--all", *scope)
        assert result.exit_code == 2
        output = plain(result.output)
        assert "wallet name is also a saved multisig's: 'cold_a'" in output
        assert ("--exclude cold_a" in output) is is_all_wallets
    assert not submits.calls and not reads

    # Leaving that wallet out is enough to sweep the others.
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "cold_a")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_b", "cold_c"]


def test_a_sweep_never_signs_for_a_multisig(fake, positions, wallet_dir, monkeypatch):
    """Even if a multisig takes a wallet's name after the up-front check, the
    last step before signing refuses: nothing is ever approved for it."""
    seed_live_stake(fake, positions)
    save_multisig("cold_a", coldkey(wallet_dir, "cold_b"), coldkey(wallet_dir, "cold_c"))
    monkeypatch.setattr(sweep_module, "_refuse_multisig_names", lambda *args, **kwargs: None)

    result = invoke(
        "--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-positions", "-w", "cold_a"
    )

    assert result.exit_code == 1
    assert "refusing to sign" in plain(result.output)
    assert fake.submissions == []
    assert "nothing was submitted for: cold_a" in plain(result.output)


def test_the_signer_must_be_the_planned_coldkey(fake, positions, wallet_dir, monkeypatch):
    """A wallet directory that changed hands between planning and signing."""
    positions[coldkey(wallet_dir, "cold_c")].append((ALICE_HOT, 31, 1.0))
    seed_live_stake(fake, positions)
    other = wallets.open_wallet("cold_c", path=wallet_dir)
    open_wallet = wallets.open_wallet

    def swapped(name, *args, **kwargs):
        return other if name == "cold_a" else open_wallet(name, *args, **kwargs)

    monkeypatch.setattr(wallets, "open_wallet", swapped)

    result = invoke(
        "--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-positions", "-w", "cold_a"
    )

    assert result.exit_code == 1
    assert "refusing to sign" in plain(result.output)
    assert fake.submissions == []


def test_the_resolved_signer_handle_is_validated_not_reopened(
    fake, positions, wallet_dir, monkeypatch
):
    """If the captured signer handle differs from the planned coldkey even
    though reopening by wallet name would return the planned coldkey,
    submission is still refused."""
    positions[coldkey(wallet_dir, "cold_c")].append((ALICE_HOT, 31, 1.0))
    seed_live_stake(fake, positions)
    other = wallets.open_wallet("cold_c", path=wallet_dir)

    async def swapped_signer(self, role="coldkey", *, pick_account=False):
        return other

    monkeypatch.setattr(cli_context.AppContext, "resolve_signing_wallet", swapped_signer)

    result = invoke(
        "--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-positions", "-w", "cold_a"
    )

    assert result.exit_code == 1
    assert "refusing to sign" in plain(result.output)
    assert fake.submissions == []
    assert "nothing was submitted for: cold_a" in plain(result.output)


@pytest.mark.parametrize(
    "flags",
    [
        ["--proxy-for", ALICE_HOT],
        ["--force-proxy-type", "Staking"],
        ["--signatory", "cold_b"],
        ["--signatory", "cold_b", "--signatory", "cold_c"],
        ["--signer", "ledger"],
    ],
    ids=["proxy", "proxy-type", "signatory", "signatories", "external-signer"],
)
def test_other_signers_are_refused_up_front(fake, positions, submits, reads, flags):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", *flags)
    assert result.exit_code == 2
    assert "signs with each local wallet's own coldkey" in plain(result.output)
    assert not submits.calls and not reads


def test_each_wallet_signs_its_own_exits_on_chain(fake, positions, wallet_dir):
    """Real submission path: every extrinsic is signed by its wallet's coldkey,
    and `all` resolves to that coldkey's stake, never another wallet's."""
    staked = seed_live_stake(fake, positions)
    queried = []
    stake_info = fake._runtime[("StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid")]

    def recorded(params):
        queried.append((params[0], params[1], int(params[2])))
        return stake_info(params)

    fake.seed_runtime("StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid", recorded)

    result = invoke("--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output

    signers = [signer for _, signer, _ in fake.submissions]
    assert signers == [coldkey(wallet_dir, name) for name in WALLETS]
    for call, signer, _ in fake.submissions:
        inner = call.params["calls"] if call.function in ("batch_all", "batch") else [call]
        for unstake in inner:
            hk, n = unstake.params["hotkey"], int(unstake.params["netuid"])
            assert unstake.params["amount_unstaked"] == staked[(hk, signer, n)]
    # `all` was only ever resolved against the signing wallet's own coldkey.
    owners = {owner for hk, owner, n in queried}
    assert owners == {coldkey(wallet_dir, name) for name in WALLETS}
    assert all(staked.get(key) for key in queried)


def test_interactive_per_wallet_confirmation_on_real_submit(
    fake, positions, wallet_dir, monkeypatch
):
    """In an interactive terminal without --yes, declining one wallet leaves its
    stake untouched while confirming the others submits them for real."""
    seed_live_stake(fake, positions)
    monkeypatch.setattr("typer.testing._NamedTextIOWrapper.isatty", lambda _: True)
    answers = iter([True, False, True])
    monkeypatch.setattr(Output, "confirm", lambda self, prompt, indent=2: next(answers))

    result = invoke("--no-mev-shield", "stake", "remove", "--all", "--all-wallets")

    assert result.exit_code == 1
    signers = [signer for _, signer, _ in fake.submissions]
    assert signers == [coldkey(wallet_dir, "cold_a"), coldkey(wallet_dir, "cold_c")]
    output = plain(result.output)
    assert "unstaked: cold_a, cold_c" in output
    assert "nothing was submitted for: cold_b" in output


# -- --claim ------------------------------------------------------------------


def test_root_claim_flag_only_applies_on_root(fake, positions, submits):
    result = invoke(
        "--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b", "--claim"
    )
    assert result.exit_code == 0, result.output
    (call,) = submits.calls
    claims = {(child.netuid, child.claim) for child in children_of(call.intent)}
    assert claims == {(0, True), (80, False), (5, False)}


async def test_a_claim_is_never_a_batch_inside_the_wallets_batch(fake, positions, wallet_dir):
    """The runtime rejects nested batches (``NoNestingCallFilter``), and a root
    exit with ``claim=True`` is itself a batch: the wallet's batch flattens it,
    claim first, so the exit includes what was just claimed."""
    positions[coldkey(wallet_dir, "cold_b")].append((BOB_HOT, 0, 1.0))
    staked = seed_live_stake(fake, positions)
    wallet = wallets.open_wallet("cold_b", path=wallet_dir)
    held = [(hk, n) for hk, owner, n in staked if owner == wallet.coldkeypub.ss58_address]
    intent = _StakeExitBatch(
        intents=[sweep_module._exit_intent(hk, n, {"claim": True}) for hk, n in held]
    )

    call = await intent.build(fake, wallet)

    assert call_names(call) == [
        "Utility.batch_all",
        "SubtensorModule.remove_stake_limit",  # subnet 5
        "SubtensorModule.remove_stake_limit",  # subnet 80
        "SubtensorModule.claim_root_with_hotkey",
        "SubtensorModule.remove_stake",
        "SubtensorModule.claim_root_with_hotkey",
        "SubtensorModule.remove_stake",
    ]
    u64_max = 2**64 - 1  # capped by the runtime to the position after the claim
    root = [inner for inner in call.params["calls"] if inner.function == "remove_stake"]
    assert [inner.params["amount_unstaked"] for inner in root] == [u64_max, u64_max]


def test_a_claiming_sweep_submits_no_nested_batch(fake, positions):
    seed_live_stake(fake, positions)

    result = invoke(
        "--yes",
        "--no-mev-shield",
        "stake",
        "remove",
        "--all",
        "--all-positions",
        "-w",
        "cold_b",
        "--claim",
    )

    assert result.exit_code == 0, result.output
    ((call, _, _),) = fake.submissions
    names = call_names(call)
    assert names[0] == "Utility.batch_all"
    assert not [name for name in names[1:] if name.startswith("Utility.")]
    assert names.count("SubtensorModule.claim_root_with_hotkey") == 1


# -- stake the chain would not release ----------------------------------------


def test_locked_stake_stays_put_and_the_rest_of_the_wallet_exits(
    fake, positions, submits, wallet_dir
):
    cold_b = coldkey(wallet_dir, "cold_b")
    lock_stake(fake, positions, {(cold_b, 80): 0.5})

    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")

    assert result.exit_code == 0, result.output
    assert exits_by_wallet(submits)["cold_b"] == [
        (hotkey(wallet_dir, "cold_b"), 5),
        (ALICE_HOT, 0),
    ]
    # The lock is cold_b's: another wallet on the same subnet still exits.
    assert exits_by_wallet(submits)["cold_c"] == [(hotkey(wallet_dir, "cold_c"), 80)]
    output = plain(result.output)
    assert "leaving 1 position(s) alone that cannot leave in full: cold_b on subnet 80" in output
    assert (
        "btcli stake remove --proxy-for self -w WALLET --hotkey H --netuid N --amount-alpha A"
        in output
    )


def test_locks_are_read_at_the_block_the_positions_were(fake, positions, submits, monkeypatch):
    blocks = []
    at = Client.at

    async def spy(self, block=None):
        blocks.append(block)
        return await at(self, block)

    monkeypatch.setattr(Client, "at", spy)
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert blocks == [100]  # the block of the (seeded) valuations


def test_a_lock_only_keeps_as_many_positions_as_it_needs(fake, positions, submits, wallet_dir):
    """A lock counts against the coldkey's total on the subnet, so the largest
    positions leave while what remains still covers it."""
    cold_b = coldkey(wallet_dir, "cold_b")
    positions[cold_b] = [(ALICE_HOT, 5, 50.0), (BOB_HOT, 5, 30.0), (ALICE_HOT, 31, 100.0)]
    lock_stake(fake, positions, {(cold_b, 5): 10.0})

    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b")

    assert result.exit_code == 0, result.output
    assert exits_by_wallet(submits)["cold_b"] == [(ALICE_HOT, 5), (ALICE_HOT, 31)]


def test_miner_collateral_pins_its_own_hotkey(fake, positions, submits, wallet_dir):
    """Collateral counts per hotkey on chain: free stake on a sibling hotkey
    cannot cover it, so the bonded position stays and its sibling leaves."""
    cold_b = coldkey(wallet_dir, "cold_b")
    positions[cold_b] = [(ALICE_HOT, 5, 50.0), (BOB_HOT, 5, 30.0)]
    lock_stake(fake, positions, {(cold_b, 5): 2.0})
    fake.seed("SubtensorModule", "MinerCollateral", [5, ALICE_HOT, cold_b], {"locked": 2 * 10**9})

    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b")

    assert result.exit_code == 0, result.output
    assert exits_by_wallet(submits)["cold_b"] == [(BOB_HOT, 5)]


def test_root_unlock_hold_keeps_immature_root_and_exits_other_positions(
    fake, positions, submits, wallet_dir
):
    """A root position still inside RootStakeUnlockInterval stays put even when
    available == total, so it does not roll back unrelated exits in the batch."""
    cold_b = coldkey(wallet_dir, "cold_b")
    positions[cold_b] = [
        (hotkey(wallet_dir, "cold_b"), 5, 30.0),  # eligible non-root
        (ALICE_HOT, 0, 0.5),  # immature root: block 100 - 70 = 30 < 50
        (BOB_HOT, 0, 0.25),  # aged root: block 100 - 20 = 80 >= 50
    ]
    lock_stake(fake, positions, {})  # available == total on every subnet
    fake.seed("SubtensorModule", "RootStakeUnlockInterval", [], 50)
    fake.seed("SubtensorModule", "LastColdkeyHotkeyStakeBlock", [cold_b, ALICE_HOT], 70)
    fake.seed("SubtensorModule", "LastColdkeyHotkeyStakeBlock", [cold_b, BOB_HOT], 20)

    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b")

    assert result.exit_code == 0, result.output
    assert exits_by_wallet(submits)["cold_b"] == [
        (hotkey(wallet_dir, "cold_b"), 5),
        (BOB_HOT, 0),
    ]
    output = plain(result.output)
    assert "leaving 1 position(s) alone that cannot leave in full: cold_b on subnet 0" in output
    assert "root unlock hold" in output


def test_root_unlock_hold_leaves_root_out_when_claiming(fake, positions, submits, wallet_dir):
    """With --claim and a nonzero RootStakeUnlockInterval, claiming refreshes the
    hold so root exits cannot run atomically; non-root positions still exit."""
    cold_b = coldkey(wallet_dir, "cold_b")
    positions[cold_b] = [
        (hotkey(wallet_dir, "cold_b"), 5, 30.0),
        (BOB_HOT, 0, 0.5),  # aged root, but --claim would refresh the hold
    ]
    lock_stake(fake, positions, {})
    fake.seed("SubtensorModule", "RootStakeUnlockInterval", [], 50)
    fake.seed("SubtensorModule", "LastColdkeyHotkeyStakeBlock", [cold_b, BOB_HOT], 0)

    result = invoke(
        "--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b", "--claim"
    )

    assert result.exit_code == 0, result.output
    assert exits_by_wallet(submits)["cold_b"] == [(hotkey(wallet_dir, "cold_b"), 5)]
    assert "leaving 1 position(s) alone that cannot leave in full: cold_b on subnet 0" in plain(
        result.output
    )


def test_a_dissolving_subnet_releases_nothing(fake, positions, submits, wallet_dir):
    cold_c = coldkey(wallet_dir, "cold_c")
    fake.seed_runtime(
        "StakeInfoRuntimeApi",
        "get_stake_availability_for_coldkeys",
        lambda params: {
            cold_c: {80: {"total": int(12.5e9), "locked": 0, "available": 0}},
        },
    )
    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_c")
    assert result.exit_code == 0, result.output
    assert not submits.calls
    assert "nothing to unstake" in result.output


def test_json_reports_stake_it_left_locked(fake, positions, submits, wallet_dir):
    cold_c = coldkey(wallet_dir, "cold_c")
    lock_stake(fake, positions, {(cold_c, 80): 12.5})
    result = invoke(
        "--json", "--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_c"
    )
    assert result.exit_code == 0, result.output
    assert json.loads(result.stdout) == {
        "unstaked_positions": 0,
        "minimum_value_tao": 0.05,
        "locked_positions": 1,
    }


def test_exits_sharing_a_subnet_are_flagged(fake, positions, submits, wallet_dir):
    """Every price limit in a batch starts from the price before it, so exits on
    one subnet add up against the same tolerance."""
    cold_b = coldkey(wallet_dir, "cold_b")
    positions[cold_b] = [(ALICE_HOT, 5, 50.0), (BOB_HOT, 5, 30.0), (ALICE_HOT, 0, 1.0)]

    result = invoke(
        "--yes", "stake", "remove", "--all", "--all-wallets", "--rate-tolerance", "0.02"
    )
    assert result.exit_code == 0, result.output
    output = plain(result.output)
    assert "2 exits of cold_b on subnet 5" in output
    assert "together they move the price more than 2.00%" in output

    result = invoke(
        "--yes", "stake", "remove", "--all", "--all-wallets", "--no-slippage-protection"
    )
    assert result.exit_code == 0, result.output
    output = plain(result.output)
    assert "2 exits of cold_b on subnet 5" in output
    assert "no price limit" in output

    # One exit per subnet (and root, which has no price) needs no note.
    positions[cold_b] = [(ALICE_HOT, 5, 50.0), (ALICE_HOT, 0, 1.0), (BOB_HOT, 0, 1.0)]
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert "exits of cold_b" not in result.output


# -- refusals before anything is read or sent ---------------------------------


def test_a_session_that_cannot_confirm_is_refused_up_front(fake, positions, submits, reads):
    result = invoke("stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 1
    output = plain(result.output)
    assert "refusing to submit without confirmation" in output
    assert "can still land" not in output
    assert not submits.calls and not reads


def test_an_invalid_option_is_a_usage_error(fake, positions, submits, reads):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--rate-tolerance", "2")
    assert result.exit_code == 2
    assert isinstance(result.exception, SystemExit)  # not a traceback
    assert "rate_tolerance must be a fraction" in plain(result.output)
    assert not submits.calls and not reads


def test_amount_and_sweep_are_exclusive(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--amount", "5")
    assert result.exit_code == 2
    assert not submits.calls


def test_json_takes_one_wallet_at_a_time(fake, positions, submits):
    result = invoke("--json", "--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 2
    assert not submits.calls
    result = invoke(
        "--json", "--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_a"
    )
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["cold_a"]
    assert "WARNING" not in result.output


def test_json_dry_run_emits_plan_json(fake, positions):
    seed_live_stake(fake, positions)
    result = invoke(
        "--json", "--dry-run", "stake", "remove", "--all", "--all-positions", "-w", "cold_a"
    )
    assert result.exit_code == 0, result.output
    plan = json.loads(result.stdout)
    assert plan["op"] == "remove_stake"
    assert plan["ok"] is True


SINGLE = ["stake", "remove", "--hotkey", BOB_HOT, "--netuid", "80", "--all"]


def test_sweep_flags_need_the_sweep(fake, positions, submits):
    for flags in (["--exclude", "cold_a"], ["--exclude", ""], ["--include-small"]):
        result = invoke("--yes", *SINGLE, *flags)
        assert result.exit_code == 2
        assert "only apply to a bulk sweep" in plain(result.output)
    assert not submits.calls


def test_misplaced_sweep_flags_honour_a_trailing_json(fake, positions, submits):
    result = invoke(*SINGLE, "--exclude", "cold_a", "--json")
    assert result.exit_code == 2
    assert "only apply to" in json.loads(result.stderr)["error"]
    assert not submits.calls


# -- what is reported ---------------------------------------------------------


def test_a_failed_wallet_does_not_stop_the_others(fake, positions, submits):
    submits.fail = {"cold_b"}
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "cold_a")
    assert result.exit_code == 1
    assert [call.wallet for call in submits.calls] == ["cold_b", "cold_c"]
    output = plain(result.output)
    assert "unstaked: cold_c" in output
    assert "failed: cold_b. Check `btcli stake list --all` before retrying" in output
    assert "your original arguments (including any `--exclude` flags)" in output
    assert "btcli stake remove --proxy-for self -w FAILED_WALLET --hotkey H --netuid N --all" in (
        output
    )
    assert "re-running `btcli stake remove --all --all-wallets`" not in output
    assert "a failed submission can still land" in output


def test_a_declined_wallet_is_not_reported_as_possibly_landed(fake, positions, submits):
    submits.decline = {"cold_b"}
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 1
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    output = plain(result.output)
    assert "unstaked: cold_a, cold_c" in output
    assert "nothing was submitted for: cold_b" in output
    assert "can still land" not in output


def test_a_failed_follow_up_does_not_hide_a_landed_exit(fake, positions, submits):
    """The root claim offered after a root exit can fail on its own."""
    submits.fail_after = {"cold_c"}
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert "unstaked: cold_a, cold_b, cold_c" in result.output


def test_ctrl_c_stops_the_sweep(fake, positions, submits):
    submits.stop = {"cold_b"}
    result = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 130
    assert [call.wallet for call in submits.calls] == ["cold_a", "cold_b"]
    output = plain(result.output)
    assert "unstaked: cold_a" in output
    assert "nothing was submitted for: cold_b, cold_c" in output


def test_dry_run_previews_every_wallet(fake, positions, submits):
    result = invoke("--dry-run", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    assert all(call.dry_run for call in submits.calls)
    assert "previewed: cold_a, cold_b, cold_c" in result.output
    assert "would be unstaked" in plain(result.output)


def test_a_dry_run_reports_what_would_not_go_through(fake, positions, submits):
    submits.decline = {"cold_a"}  # the plan of cold_a is not OK
    result = invoke("--dry-run", "stake", "remove", "--all", "--all-wallets")
    assert result.exit_code == 1
    output = plain(result.output)
    assert "previewed: cold_b, cold_c" in output
    assert "would not go through: cold_a" in output
    assert "submitted" not in output and "can still land" not in output


def test_json_reports_nothing_to_unstake(fake, positions, submits):
    positions.clear()
    result = invoke(
        "--json", "--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_a"
    )
    assert result.exit_code == 0, result.output
    assert json.loads(result.output) == {
        "unstaked_positions": 0,
        "minimum_value_tao": 0.05,
        "locked_positions": 0,
    }


# -- the single-position command is untouched ---------------------------------


def test_single_position_form_is_unchanged(fake, positions, submits):
    result = invoke("--yes", "-w", "cold_b", *SINGLE)
    assert result.exit_code == 0, result.output
    (call,) = submits.calls
    assert isinstance(call.intent, RemoveStake)
    assert (call.intent.hotkey_ss58, call.intent.netuid, call.intent.amount_alpha) == (
        BOB_HOT,
        80,
        ALL,
    )
    assert "proxy_for" not in call.kwargs  # the generated command's own path
    assert "stake remove --all" not in result.output  # no sweep plan


def test_all_with_a_netuid_still_means_one_position(fake, positions, submits, wallet_dir):
    """Without `--hotkey`, `--netuid N --all` is the wallet's own hotkey there,
    as it always was: never every hotkey, and never another wallet's."""
    result = invoke("--yes", "-w", "cold_b", "stake", "remove", "--netuid", "80", "--all")
    assert result.exit_code == 0, result.output
    (call,) = submits.calls
    assert exits_of(call.intent) == [(hotkey(wallet_dir, "cold_b"), 80)]
    assert "WARNING" not in result.output


def test_all_with_a_hotkey_without_netuid_stays_single_position(fake, positions, submits):
    result = invoke("--yes", "-w", "cold_b", "stake", "remove", "--hotkey", BOB_HOT, "--all")
    assert result.exit_code == 2
    assert "missing required option: --netuid" in plain(result.output)
    assert not submits.calls


@pytest.mark.parametrize("force_terminal", [None, True], ids=["plain", "ci-colors"])
def test_help_documents_the_sweep(monkeypatch, force_terminal):
    # Typer forces a styled, boxed terminal under GITHUB_ACTIONS.
    monkeypatch.setattr("typer.rich_utils.FORCE_TERMINAL", force_terminal)
    result = invoke("stake", "remove", "--help")
    assert result.exit_code == 0, result.output
    text = plain(result.output)
    for flag in ("--all-positions", "--all-wallets", "--exclude", "--include-small"):
        assert flag in text
    assert "every local wallet on disk" in text


def test_tx_remove_stake_has_no_sweep_flags():
    result = invoke("tx", "remove-stake", "--help")
    assert result.exit_code == 0
    text = plain(result.output)
    for flag in ("--all-positions", "--all-wallets", "--exclude", "--include-small"):
        assert flag not in text


# -- per-extrinsic weight limit preflight -------------------------------------


def seed_block_weights(
    fake: FakeSubstrate,
    *,
    max_ref_time: int = 2_599_891_843_000,
    max_proof_size: int = 2**64 - 1,
) -> None:
    fake.seed_constant(
        "System",
        "BlockWeights",
        {
            "per_class": {
                "normal": {
                    "max_extrinsic": {
                        "ref_time": max_ref_time,
                        "proof_size": max_proof_size,
                    }
                }
            }
        },
    )


def test_overweight_batch_is_refused_before_signing_or_shielding(fake, positions, wallet_dir):
    """When a wallet's atomic batch exceeds System.BlockWeights max_extrinsic,
    preflight stops with a specific error before confirmation or MEV-shield
    carrier submission (zero fee paid, no silent inner-tx drop)."""
    seed_live_stake(fake, positions)
    seed_block_weights(fake)
    fake.weight = {"ref_time": 2_600_209_825_364, "proof_size": 0}
    fake.mev_key = b"\x01" * 1184
    fake.seed("System", "Account", [coldkey(wallet_dir, "cold_b")], {"data": {"free": 10**10}})

    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b")

    assert result.exit_code == 1
    assert not fake.submissions
    output = plain(result.output)
    assert (
        "wallet 'cold_b' has 3 positions whose combined transaction weight exceeds "
        "the chain's per-extrinsic weight limit" in output
    )
    assert "ref_time 2,600,209,825,364 > max 2,599,891,843,000" in output
    assert "btcli stake remove --proxy-for self -w WALLET --hotkey H --netuid N --all" in output
    assert "nothing was submitted for: cold_b" in output
    assert "can still land" not in output


def test_overweight_proof_size_is_also_refused(fake, positions):
    seed_live_stake(fake, positions)
    seed_block_weights(fake, max_ref_time=10**12, max_proof_size=100_000)
    fake.weight = {"ref_time": 500, "proof_size": 100_001}

    result = invoke(
        "--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-positions", "-w", "cold_b"
    )

    assert result.exit_code == 1
    assert not fake.submissions
    assert "proof_size 100,001 > max 100,000" in plain(result.output)


def test_batch_at_exact_max_extrinsic_weight_is_allowed(fake, positions):
    """Substrate's CheckWeight uses strict `any_gt`, so weight == max_extrinsic fits."""
    seed_live_stake(fake, positions)
    seed_block_weights(fake, max_ref_time=2_599_891_843_000, max_proof_size=50_000)
    fake.weight = {"ref_time": 2_599_891_843_000, "proof_size": 50_000}

    result = invoke(
        "--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-positions", "-w", "cold_b"
    )

    assert result.exit_code == 0, result.output
    assert len(fake.submissions) == 1


def test_overweight_batch_shows_violation_in_dry_run(fake, positions):
    seed_live_stake(fake, positions)
    seed_block_weights(fake)
    fake.weight = {"ref_time": 2_700_000_000_000, "proof_size": 0}

    result = invoke(
        "--dry-run",
        "--no-mev-shield",
        "stake",
        "remove",
        "--all",
        "--all-positions",
        "-w",
        "cold_b",
    )

    assert result.exit_code == 1
    assert not fake.submissions
    output = plain(result.output)
    assert "exceeds the chain's per-extrinsic weight limit" in output
    assert "would not go through: cold_b" in output


def test_overweight_wallet_does_not_block_other_wallets_in_all_wallets_sweep(
    fake, positions, wallet_dir, monkeypatch
):
    """An overweight wallet is refused as unsent while other wallets still sweep,
    and weight estimation receives the mortal signing era period."""
    from bittensor.settings import DEFAULT_ERA_PERIOD

    seed_live_stake(fake, positions)
    seed_block_weights(fake, max_ref_time=200_000_000_000)
    seen_periods: list[int | None] = []

    async def dynamic_weight(call, keypair, *, period=None):
        seen_periods.append(period)
        if call.function == "batch_all":
            return {"ref_time": 278_000_000_000, "proof_size": 0}
        return {"ref_time": 92_838_936_000, "proof_size": 0}

    monkeypatch.setattr(fake, "estimate_weight", dynamic_weight)

    result = invoke("--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-wallets")

    assert result.exit_code == 1
    signers = [signer for _, signer, _ in fake.submissions]
    assert signers == [coldkey(wallet_dir, "cold_a"), coldkey(wallet_dir, "cold_c")]
    assert seen_periods == [DEFAULT_ERA_PERIOD]
    output = plain(result.output)
    assert "wallet 'cold_b' has 3 positions" in output
    assert "unstaked: cold_a, cold_c" in output
    assert "nothing was submitted for: cold_b" in output


def test_weight_check_tolerates_estimate_weight_failure(fake, positions, monkeypatch):
    seed_live_stake(fake, positions)
    seed_block_weights(fake)

    async def failing_weight(call, keypair, *, period=None):
        raise RuntimeError("rpc unavailable")

    monkeypatch.setattr(fake, "estimate_weight", failing_weight)

    result = invoke(
        "--yes", "--no-mev-shield", "stake", "remove", "--all", "--all-positions", "-w", "cold_b"
    )

    assert result.exit_code == 0, result.output
    assert len(fake.submissions) == 1
    assert "could not verify per-extrinsic weight limit" in plain(result.output)


def test_exclude_and_dedup_match_coldkey_across_ss58_prefix_and_receiving_format(
    fake, positions, submits, tmp_path, monkeypatch
):
    from bittensor.receiving import receiving_address
    from bittensor.sp_core import ss58_decode, ss58_encode

    wdir = tmp_path / "alt_wallets"
    wallets.create(name="primary", hotkey="default", path=str(wdir), use_password=False)
    primary = wallets.open_wallet("primary", path=str(wdir))
    raw_ss58 = primary.coldkeypub.ss58_address
    prefix0 = ss58_encode(ss58_decode(raw_ss58), 0)
    receiving = receiving_address(primary.coldkeypub)

    for alias_name, encoded in (("alt_prefix0", prefix0), ("alt_receiving", receiving)):
        alias_dir = wdir / alias_name
        shutil.copytree(wdir / "primary", alias_dir)
        pub_file = alias_dir / "coldkeypub.txt"
        data = json.loads(pub_file.read_text())
        data["ss58Address"] = encoded
        pub_file.write_text(json.dumps(data))

    monkeypatch.setenv("BT_WALLET_PATH", str(wdir))
    positions.clear()
    positions[raw_ss58] = [(ALICE_HOT, 31, 1000.0)]
    positions[prefix0] = [(ALICE_HOT, 31, 1000.0)]
    positions[receiving] = [(ALICE_HOT, 31, 1000.0)]
    lock_stake(fake, positions, {})

    res_ex = invoke("--yes", "stake", "remove", "--all", "--all-wallets", "--exclude", "primary")
    assert res_ex.exit_code == 0, res_ex.output
    assert submits.calls == []

    res_all = invoke("--yes", "stake", "remove", "--all", "--all-wallets")
    assert res_all.exit_code == 0, res_all.output
    assert len(submits.calls) == 1


def test_absent_availability_and_disabled_subtoken_stay_locked(fake, positions, submits):
    # Absent/unreportable subnet availability (0 total, 0 available) must stay locked.
    fake.seed_runtime(
        "StakeInfoRuntimeApi", "get_stake_availability_for_coldkeys", lambda _params: {}
    )
    res_absent = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_a")
    assert res_absent.exit_code == 0, res_absent.output
    assert submits.calls == []
    assert "cannot leave in full" in plain(res_absent.output)

    # Active availability but SubtokenEnabled == False must stay locked.
    lock_stake(fake, positions, {})
    fake.seed("SubtensorModule", "SubtokenEnabled", [31], False)
    res_disabled = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_a")
    assert res_disabled.exit_code == 0, res_disabled.output
    assert submits.calls == []
    assert "cannot leave in full" in plain(res_disabled.output)


def test_plan_does_not_linkify_urls_in_untrusted_subnet_names(
    fake, positions, submits, monkeypatch
):
    monkeypatch.setattr(
        "bittensor.config.load_subnet_names",
        lambda _network: {31: "Sneaky https://evil.example/phish"},
    )
    links: list[str] = []
    orig_linked = Output._linked_text

    def spy_linked(self, *args, **kwargs):
        rendered = orig_linked(self, *args, **kwargs)
        for span in rendered.spans:
            if isinstance(span.style, str) and "link " in span.style:
                links.append(span.style)
        return rendered

    monkeypatch.setattr(Output, "_linked_text", spy_linked)
    result = invoke("--dry-run", "stake", "remove", "--all", "--all-positions", "-w", "cold_a")
    assert result.exit_code == 0, result.output
    assert not any("evil.example" in link for link in links)


def test_shield_carrier_limit_is_a_hard_block_in_preflight(
    fake, positions, wallet_dir, monkeypatch
):
    import asyncio

    import bittensor.executor as executor_mod
    from bittensor._transport.extrinsics import MAX_SHIELDED_CIPHERTEXT_BYTES

    seed_live_stake(fake, positions)
    w = wallets.open_wallet("cold_a", path=wallet_dir)
    intent = RemoveStake(ALICE_HOT, 31, ALL)

    async def too_big(*_args, **_kwargs):
        raise ValueError(
            f"encrypted transaction exceeds the {MAX_SHIELDED_CIPHERTEXT_BYTES}-byte carrier limit"
        )

    fake.seed("MevShield", "NextKey", [], bytes(32))
    monkeypatch.setattr(executor_mod, "estimate_shielded_carrier_fee", too_big)
    preview = asyncio.run(executor_mod.Executor(fake).preflight(intent, w, shielded=True))
    assert any("carrier limit" in block for block in preview.blocks)


def test_zero_tao_batch_does_not_downgrade_mev_shield_as_alpha_fee(
    fake, positions, wallet_dir, monkeypatch
):
    seed_live_stake(fake, positions)
    fake.seed("MevShield", "NextKey", [], bytes(32))
    fake.seed("System", "Account", [coldkey(wallet_dir, "cold_b")], {"data": {"free": 0}})

    async def fake_shortfall(self, client, fee_payer_ss58, **kwargs):
        return "free TAO (0) cannot cover the MEV-shield outer carrier fee"

    monkeypatch.setattr(cli_context.AppContext, "_shield_outer_fee_shortfall", fake_shortfall)
    result = invoke("--yes", "stake", "remove", "--all", "--all-positions", "-w", "cold_b")
    assert result.exit_code == 1
    assert not fake.submissions
    output = plain(result.output)
    assert "cannot pay transaction fees in alpha" in output


def test_root_claim_followup_forwards_validate_signer(fake, wallet_dir, monkeypatch):
    import bittensor.cli.prompt as prompt_mod

    ctx = cli_context.AppContext(
        network="local",
        wallet_name="cold_b",
        hotkey_name="default",
        wallet_path=wallet_dir,
        dry_run=False,
        assume_yes=False,
        output=Output(json_mode=False),
    )
    seen: list[object] = []

    def fake_run(fn):
        return 10**9

    def fake_submit(intent, **kwargs):
        seen.append(kwargs.get("validate_signer"))
        return SimpleNamespace(success=True)

    monkeypatch.setattr(ctx, "run", fake_run)
    monkeypatch.setattr(ctx, "submit", fake_submit)
    monkeypatch.setattr(prompt_mod, "interactive", lambda _ctx: True)
    monkeypatch.setattr(ctx.output, "confirm", lambda *_a, **_kw: True)
    validator = lambda _signer: None  # noqa: E731
    ctx._maybe_offer_root_claim(
        RemoveStake(ALICE_HOT, 0, 1.0, claim=False), validate_signer=validator
    )
    assert seen == [validator]


def test_root_claim_followup_reads_and_claims_as_the_proxied_account(fake, wallet_dir, monkeypatch):
    import asyncio

    import bittensor.cli.prompt as prompt_mod
    from bittensor.receiving import receiving_address
    from bittensor.sp_core import CRYPTO_HASHED, Keypair

    proxied = Keypair.create_from_seed(bytes([4]) * 32, CRYPTO_HASHED).public_only()
    ctx = cli_context.AppContext(
        network="local",
        wallet_name="cold_b",
        hotkey_name="default",
        wallet_path=wallet_dir,
        dry_run=False,
        assume_yes=False,
        output=Output(json_mode=False),
    )
    owners: list[str] = []
    claims: list[object] = []

    async def fake_claimable(_substrate, owner, _hotkey):
        owners.append(owner)
        return 10**9

    def fake_submit(intent, **kwargs):
        claims.append(kwargs.get("proxy_for"))
        return SimpleNamespace(success=True)

    monkeypatch.setattr(cli_context, "_root_claimable_rao", fake_claimable)
    monkeypatch.setattr(ctx, "run", lambda fn: asyncio.run(fn(SimpleNamespace(_substrate=None))))
    monkeypatch.setattr(ctx, "submit", fake_submit)
    monkeypatch.setattr(prompt_mod, "interactive", lambda _ctx: True)
    monkeypatch.setattr(ctx.output, "confirm", lambda *_a, **_kw: True)
    ctx._maybe_offer_root_claim(
        RemoveStake(ALICE_HOT, 0, 1.0, claim=False),
        origin=receiving_address(proxied),
        signer=wallets.open_wallet(name="cold_b", path=wallet_dir),
        proxy_for="team-proxy",
    )
    assert owners == [proxied.ss58_address]
    assert claims == ["team-proxy"]


def test_root_unstake_offers_the_claim_through_its_proxy(fake, positions, wallet_dir, monkeypatch):
    real = coldkey(wallet_dir, "cold_c")
    positions[real].append((ALICE_HOT, 0, 1.0))
    seed_live_stake(fake, positions)
    offered: list[tuple] = []
    monkeypatch.setattr(
        cli_context.AppContext,
        "_maybe_offer_root_claim",
        lambda self, intent, **kw: offered.append((kw["origin"], kw["proxy_for"])),
    )
    result = invoke(
        "--yes",
        "--no-mev-shield",
        "stake",
        "remove",
        "--netuid",
        "0",
        "--hotkey",
        ALICE_HOT,
        "--amount",
        "0.5",
        "-w",
        "cold_b",
        "--proxy-for",
        real,
    )
    assert result.exit_code == 0, result.output
    assert offered == [(real, real)]
