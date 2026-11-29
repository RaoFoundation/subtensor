"""`btcli stake remove --all`: exit every stake position of the local wallets.

Without `--hotkey`/`--netuid`, `--all` sweeps every wallet on disk (or the one
`-w` names): each wallet's positions exit in one atomic transaction that its
own coldkey signs. Positions worth under τ0.05 stay put unless
`--include-small` (then only those under τ0.0001); `--exclude` keeps named
wallets out, matched by coldkey.
"""

from __future__ import annotations

import json
import shutil
from pathlib import Path
from types import SimpleNamespace

import pytest
import typer
from typer.testing import CliRunner

import bittensor.cli.context as cli_context
import bittensor.cli.stake_sweep as sweep_module
from bittensor import wallets
from bittensor.balance import Balance
from bittensor.cli.main import app
from bittensor.client import Client
from bittensor.intents import Batch, RemoveStake
from bittensor.intents._money import ALL
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE_HOT, BOB_HOT

runner = CliRunner()
WALLETS = ("payout", "resi", "templar")
# TAO per alpha on each subnet (netuid 0 is TAO itself).
PRICES = {0: 1.0, 5: 0.012, 31: 0.0047, 80: 0.0136}


@pytest.fixture(scope="module")
def wallet_dir(tmp_path_factory) -> str:
    path = tmp_path_factory.mktemp("wallets")
    for name in WALLETS:
        wallets.create(name=name, hotkey="default", path=str(path), use_password=False)
    # A second directory holding resi's coldkey: an alias, not another wallet.
    shutil.copytree(path / "resi", path / "resi-copy")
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
def positions(monkeypatch, wallet_dir):
    """Stake per coldkey: {coldkey: [(hotkey, netuid, alpha)]}; editable per test."""
    book = {
        coldkey(wallet_dir, "payout"): [(ALICE_HOT, 31, 1291.474404562)],
        coldkey(wallet_dir, "resi"): [
            (hotkey(wallet_dir, "resi"), 5, 28.00813429),  # τ0.336
            (BOB_HOT, 80, 9.5),  # τ0.129
            (ALICE_HOT, 0, 0.25),  # τ0.25 (root)
        ],
        coldkey(wallet_dir, "templar"): [(hotkey(wallet_dir, "templar"), 80, 12.63431442)],
    }

    async def fake_valuations(client, wanted):
        def value(stake):
            return Balance(int(stake.rao * PRICES[stake.netuid]), 0)

        valuations = {}
        for _, ss58 in wanted:
            held = [
                SimpleNamespace(hotkey=hk, netuid=n, stake=Balance(int(alpha * 1e9), n))
                for hk, n, alpha in book.get(ss58, [])
            ]
            valuations[ss58] = SimpleNamespace(positions=held, spot_value=value)
        return {}, valuations

    monkeypatch.setattr(sweep_module, "fetch_coldkey_balances_and_valuations", fake_valuations)
    return book


@pytest.fixture()
def submits(monkeypatch):
    """Record every submission instead of executing it; ``fail`` / ``stop``
    name wallets whose submission raises Exit(1) / Exit(130)."""
    record = SimpleNamespace(calls=[], fail=set(), stop=set())

    def submit(self, intent, **kwargs):
        record.calls.append(
            SimpleNamespace(
                wallet=self.wallet_name,
                wallet_given=self.wallet_given,
                intent=intent,
                kwargs=kwargs,
                dry_run=self.dry_run,
            )
        )
        if self.wallet_name in record.stop:
            raise typer.Exit(130)
        if self.wallet_name in record.fail:
            raise typer.Exit(1)
        return None if self.dry_run else SimpleNamespace(success=True)

    monkeypatch.setattr(cli_context.AppContext, "submit", submit)
    return record


def invoke(*args: str):
    return runner.invoke(app, list(args))


def exits_of(intent) -> list[tuple[str, int]]:
    children = intent._children if isinstance(intent, Batch) else [intent]
    return [(child.hotkey_ss58, child.netuid) for child in children]


def test_every_wallet_exits_in_its_own_transaction(fake, positions, submits, wallet_dir):
    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    for call in submits.calls:
        assert call.wallet_given is True
        assert call.kwargs["proxy_for"] == "self"  # never a configured default proxy
    payout, resi, templar = submits.calls
    assert isinstance(payout.intent, RemoveStake)
    assert exits_of(payout.intent) == [(ALICE_HOT, 31)]
    assert isinstance(resi.intent, Batch)
    # Largest value first within a wallet: τ0.336 on 5, τ0.25 on root, τ0.129 on 80.
    assert exits_of(resi.intent) == [(hotkey(wallet_dir, "resi"), 5), (ALICE_HOT, 0), (BOB_HOT, 80)]
    assert exits_of(templar.intent) == [(hotkey(wallet_dir, "templar"), 80)]
    for call in submits.calls:
        children = call.intent._children if isinstance(call.intent, Batch) else [call.intent]
        for child in children:
            assert child.amount_alpha == ALL
            assert child.slippage_protection is True
            assert child.rate_tolerance == pytest.approx(0.05)
    assert "unstaked: payout, resi, templar" in result.output


def test_plan_lists_each_position_with_its_symbol_last(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output
    plan = [line for line in result.output.splitlines() if line.lstrip().startswith(WALLETS)]
    assert len(plan) == 5
    payout = next(line for line in plan if line.lstrip().startswith("payout"))
    assert "1,291.474404562" in payout and "6.069929" in payout
    assert "5 positions in 3 wallets" in result.output


def test_small_positions_need_include_small(fake, positions, submits, wallet_dir):
    resi = coldkey(wallet_dir, "resi")
    positions[resi].append((BOB_HOT, 5, 1.0))  # worth τ0.012: under τ0.05
    positions[resi].append((ALICE_HOT, 5, 0.004))  # worth τ0.000048: under one fee

    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output
    resi_call = next(call for call in submits.calls if call.wallet == "resi")
    assert (BOB_HOT, 5) not in exits_of(resi_call.intent)
    assert "leaving 2 position(s) worth under τ0.05 alone" in result.output
    assert "add --include-small" in result.output

    submits.calls.clear()
    result = invoke("--yes", "stake", "remove", "--all", "--include-small")
    assert result.exit_code == 0, result.output
    resi_call = next(call for call in submits.calls if call.wallet == "resi")
    assert (BOB_HOT, 5) in exits_of(resi_call.intent)
    assert (ALICE_HOT, 5) not in exits_of(resi_call.intent)
    assert "leaving 1 position(s) worth under τ0.0001 alone (the fee would eat them)" in (
        result.output
    )


def test_exclude_keeps_wallets_out_by_coldkey(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--exclude", "payout,templar")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["resi"]
    assert "leaving 2 position(s) in excluded wallet(s) payout, templar alone" in result.output

    # Excluding the alias directory excludes the coldkey, so resi is out too.
    submits.calls.clear()
    result = invoke("--yes", "stake", "remove", "--all", "--exclude", "resi-copy")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["payout", "templar"]


def test_a_shared_coldkey_is_swept_once(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls].count("resi") == 1
    assert "resi-copy" not in [call.wallet for call in submits.calls]


def test_unknown_exclude_name_is_an_error(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--exclude", "nope")
    assert result.exit_code == 2
    assert "no wallet named 'nope'" in result.output
    assert not submits.calls


def test_wallet_flag_sweeps_only_that_wallet(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "-w", "templar")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["templar"]


def test_a_failed_wallet_does_not_stop_the_others(fake, positions, submits):
    submits.fail = {"resi"}
    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 1
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    assert "unstaked: payout, templar" in result.output
    output = " ".join(result.output.split())
    assert "not unstaked: resi" in output
    assert "Check `btcli stake list --all` before retrying" in output


def test_ctrl_c_stops_the_sweep(fake, positions, submits):
    submits.stop = {"payout"}
    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 130
    assert [call.wallet for call in submits.calls] == ["payout"]


def test_dry_run_previews_every_wallet(fake, positions, submits):
    result = invoke("--dry-run", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == list(WALLETS)
    assert all(call.dry_run for call in submits.calls)
    assert "previewed: payout, resi, templar" in result.output


def test_nothing_to_unstake(fake, positions, submits):
    positions.clear()
    result = invoke("--yes", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output
    assert "nothing to unstake worth τ0.05 or more" in result.output
    assert not submits.calls


def test_json_takes_one_wallet_at_a_time(fake, positions, submits):
    result = invoke("--json", "--yes", "stake", "remove", "--all")
    assert result.exit_code == 2
    assert not submits.calls
    result = invoke("--json", "--yes", "stake", "remove", "--all", "-w", "payout")
    assert result.exit_code == 0, result.output
    assert [call.wallet for call in submits.calls] == ["payout"]


def test_sweep_refuses_a_proxy(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--proxy-for", ALICE_HOT)
    assert result.exit_code == 2
    assert "signs with each local wallet's own coldkey" in result.output
    assert not submits.calls


def test_amount_and_sweep_are_exclusive(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "--amount", "5")
    assert result.exit_code == 2
    assert not submits.calls


def test_single_position_form_is_unchanged(fake, positions, submits):
    result = invoke(
        "--yes", "-w", "resi", "stake", "remove", "--hotkey", BOB_HOT, "--netuid", "80", "--all"
    )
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


def test_sweep_flags_need_the_sweep(fake, positions, submits):
    result = invoke(
        "--yes",
        "stake",
        "remove",
        "--hotkey",
        BOB_HOT,
        "--netuid",
        "80",
        "--all",
        "--exclude",
        "payout",
    )
    assert result.exit_code == 2
    assert "only apply to stake remove --all" in " ".join(result.output.split())
    assert not submits.calls


def test_each_wallet_signs_its_own_exits_on_chain(fake, positions, wallet_dir):
    """Real submission path: every extrinsic is signed by its wallet's coldkey,
    and `all` resolves to that coldkey's stake, never another wallet's."""
    staked = {
        (hk, coldkey_ss58, n): int(alpha * 1e9)
        for coldkey_ss58, held in positions.items()
        for hk, n, alpha in held
    }
    queried = []

    def stake_info(params):
        hk, ck, n = params[0], params[1], int(params[2])
        queried.append((hk, ck, n))
        return {"stake": staked.get((hk, ck, n), 0)}

    fake.seed_runtime("StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid", stake_info)
    fake.seed_default("System", "Account", {"data": {"free": 10**12, "reserved": 0, "frozen": 0}})
    fake.seed("AdminUtils", "HashedAccountsEnabled", [], False)

    result = invoke("--yes", "--no-mev-shield", "stake", "remove", "--all")
    assert result.exit_code == 0, result.output

    signers = [signer for _, signer, _ in fake.submissions]
    assert signers == [coldkey(wallet_dir, name) for name in WALLETS]
    for call, signer, _ in fake.submissions:
        inner = call.params["calls"] if call.function in ("batch_all", "batch") else [call]
        for unstake in inner:
            hk, n = unstake.params["hotkey"], int(unstake.params["netuid"])
            assert unstake.params["amount_unstaked"] == staked[(hk, signer, n)]
    # `all` was only ever resolved against the signing wallet's own coldkey.
    owners = {ck for hk, ck, n in queried}
    assert owners == {coldkey(wallet_dir, name) for name in WALLETS}
    assert all(staked.get(key) for key in queried)


def test_help_documents_the_sweep():
    result = invoke("stake", "remove", "--help")
    assert result.exit_code == 0, result.output
    text = " ".join(result.output.split())
    for flag in ("--exclude", "--include-small"):
        assert flag in text
    assert "every position of every local wallet" in text


def test_json_reports_nothing_to_unstake(fake, positions, submits):
    positions.clear()
    result = invoke("--json", "--yes", "stake", "remove", "--all", "-w", "payout")
    assert result.exit_code == 0, result.output
    assert json.loads(result.output) == {"unstaked_positions": 0, "minimum_value_tao": 0.05}


def test_root_claim_flag_only_applies_on_root(fake, positions, submits):
    result = invoke("--yes", "stake", "remove", "--all", "-w", "resi", "--claim")
    assert result.exit_code == 0, result.output
    (call,) = submits.calls
    claims = {(child.netuid, child.claim) for child in call.intent._children}
    assert claims == {(0, True), (80, False), (5, False)}


def test_tx_remove_stake_has_no_sweep_flags():
    result = invoke("tx", "remove-stake", "--help")
    assert result.exit_code == 0
    assert "--include-small" not in result.output
    assert Path(sweep_module.__file__).name == "stake_sweep.py"
