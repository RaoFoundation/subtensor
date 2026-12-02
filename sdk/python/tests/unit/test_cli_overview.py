"""`btcli overview`: every UID the local wallets' hotkeys hold, with its metrics.

It covers every wallet on disk unless ``-w`` (or ``BT_WALLET``) names one;
``--all`` always means every wallet and ``--netuid`` keeps one subnet. The
registrations are the ones `wallet registrations` lists. The numbers come
from one `neurons` read (``NeuronInfoRuntimeApi.get_neurons_lite``) per subnet
the hotkeys are registered on, at the same block as the registration reads.
"""

from __future__ import annotations

import json
import re

import pytest
from typer.testing import CliRunner

import bittensor.cli.context as cli_context
from bittensor import wallets
from bittensor.cli.helpers import wallet_neuron_rows
from bittensor.cli.main import app
from bittensor.client import Client
from bittensor.settings import U16_MAX
from bittensor.sp_core import Keypair
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.receiving import descriptor_receiving_address
from tests.harness.samples import ALICE, ALICE_HOT, BOB, BOB_HOT

runner = CliRunner()

_WALLET = "testwallet"
_SECOND = "second"


def neuron(uid: int, hotkey: str, coldkey: str = BOB, **fields) -> dict:
    """A decoded ``NeuronInfoLite`` record (the fields the CLI reads, plus the rest)."""
    record = {
        "uid": uid,
        "hotkey": hotkey,
        "coldkey": coldkey,
        "netuid": 0,
        "active": True,
        "validator_permit": False,
        "last_update": 0,
        "stake": [(coldkey, 0)],
        "emission": 0,
        "incentive": 0,
        "dividends": 0,
        "rank": 0,
        "trust": 0,
        "consensus": 0,
        "validator_trust": 0,
        "pruning_score": 0,
        "axon_info": {},
        "prometheus_info": {},
    }
    stake = fields.pop("stake", None)
    if stake is not None:
        record["stake"] = [(coldkey, stake)]
    record.update(fields)
    return record


def register(chain: FakeSubstrate, hotkey: str, uids: dict[int, int | None]) -> None:
    """Seed where ``hotkey`` holds a UID. The fake answers every unseeded
    ``Uids`` lookup with uid 0, so "not registered" is seeded as None."""
    for netuid, uid in uids.items():
        chain.seed("SubtensorModule", "Uids", [netuid, hotkey], uid)


def serve_neurons(chain: FakeSubstrate, by_netuid: dict[int, list[dict]]) -> list[int]:
    """Answer ``get_neurons_lite`` per netuid; return the netuids it was asked for."""
    asked: list[int] = []

    def get_neurons_lite(params):
        asked.append(int(params[0]))
        return by_netuid.get(int(params[0]), [])

    chain.seed_runtime("NeuronInfoRuntimeApi", "get_neurons_lite", get_neurons_lite)
    return asked


def slots(rows: list[dict]) -> list[dict]:
    return [slot for row in rows for hk in row["hotkeys"] for slot in hk["registrations"]]


# -- the helper --------------------------------------------------------------


async def test_each_registration_gains_its_neuron_metrics():
    chain = FakeSubstrate()
    chain.block = 1000
    chain.seed_map("SubtensorModule", "IsNetworkMember", [(1, True), (5, True)])
    register(chain, ALICE_HOT, {1: 3, 5: 0})
    asked = serve_neurons(
        chain,
        {
            1: [
                neuron(0, BOB_HOT),
                neuron(
                    3,
                    ALICE_HOT,
                    ALICE,
                    stake=2_500_000_000,
                    emission=123_456_789,
                    incentive=32_768,
                    last_update=900,
                ),
            ],
            5: [
                neuron(
                    0,
                    ALICE_HOT,
                    ALICE,
                    active=False,
                    validator_permit=True,
                    dividends=U16_MAX,
                    last_update=0,
                )
            ],
        },
    )

    rows, block = await wallet_neuron_rows(
        Client("local", substrate=chain), [("main", ALICE, [("miner", ALICE_HOT)])]
    )

    assert block == 1000
    assert asked == [1, 5]  # one neurons read per registered subnet
    first, second = slots(rows)
    assert (first["netuid"], first["uid"]) == (1, 3)
    assert first["stake"].rao == 2_500_000_000 and first["stake"].netuid == 1
    assert first["stake_alpha"] == pytest.approx(2.5)
    assert first["emission"].rao == 123_456_789 and first["emission"].netuid == 1
    assert first["emission_alpha"] == pytest.approx(0.123456789)
    assert first["incentive"] == pytest.approx(32_768 / U16_MAX)
    assert first["dividends"] == 0
    assert first["active"] is True and first["validator_permit"] is False
    assert first["last_update"] == 900
    assert first["blocks_since_update"] == 100

    assert (second["netuid"], second["uid"]) == (5, 0)
    assert second["active"] is False and second["validator_permit"] is True
    assert second["dividends"] == pytest.approx(1.0)
    assert second["last_update"] == 0
    assert second["blocks_since_update"] is None  # never updated


async def test_registration_rows_keep_their_shape():
    chain = FakeSubstrate()
    chain.seed_map("SubtensorModule", "IsNetworkMember", [(1, True)])
    register(chain, ALICE_HOT, {1: 3})
    serve_neurons(chain, {1: [neuron(3, ALICE_HOT, ALICE)]})

    rows, _ = await wallet_neuron_rows(
        Client("local", substrate=chain), [("main", ALICE, [("miner", ALICE_HOT)])]
    )

    assert [{k: v for k, v in row.items() if k != "hotkeys"} for row in rows] == [
        {"wallet": "main", "coldkey": ALICE}
    ]
    hotkey = rows[0]["hotkeys"][0]
    assert {k: v for k, v in hotkey.items() if k != "registrations"} == {
        "name": "miner",
        "hotkey": ALICE_HOT,
        "local": True,
    }


async def test_unregistered_hotkeys_read_no_neurons():
    chain = FakeSubstrate()
    chain.seed_map("SubtensorModule", "IsNetworkMember", [(1, True)])
    register(chain, ALICE_HOT, {1: None})
    asked = serve_neurons(chain, {1: [neuron(0, BOB_HOT)]})

    rows, _ = await wallet_neuron_rows(
        Client("local", substrate=chain), [("main", ALICE, [("miner", ALICE_HOT)])]
    )

    assert rows[0]["hotkeys"][0]["registrations"] == []
    assert asked == []


async def test_netuid_filter_reads_only_that_subnet():
    chain = FakeSubstrate()
    register(chain, ALICE_HOT, {1: 3, 5: 0})
    asked = serve_neurons(chain, {1: [neuron(3, ALICE_HOT)], 5: [neuron(0, ALICE_HOT)]})

    rows, _ = await wallet_neuron_rows(
        Client("local", substrate=chain), [("main", ALICE, [("miner", ALICE_HOT)])], netuid=5
    )

    assert [(slot["netuid"], slot["uid"]) for slot in slots(rows)] == [(5, 0)]
    assert asked == [5]


async def test_uid_missing_from_neuron_list_keeps_registration_without_numbers():
    chain = FakeSubstrate()
    chain.seed_map("SubtensorModule", "IsNetworkMember", [(1, True)])
    register(chain, ALICE_HOT, {1: 7})
    serve_neurons(chain, {1: [neuron(0, BOB_HOT)]})

    rows, _ = await wallet_neuron_rows(
        Client("local", substrate=chain), [("main", ALICE, [("miner", ALICE_HOT)])]
    )

    (slot,) = slots(rows)
    assert (slot["netuid"], slot["uid"]) == (1, 7)
    assert slot["stake"] is None and slot["incentive"] is None
    assert slot["blocks_since_update"] is None


async def test_neuron_under_another_hotkey_is_not_attributed():
    """A UID whose neuron record names a different hotkey (it changed hands)
    must not show someone else's numbers as yours."""
    chain = FakeSubstrate()
    chain.seed_map("SubtensorModule", "IsNetworkMember", [(1, True)])
    register(chain, ALICE_HOT, {1: 3})
    serve_neurons(chain, {1: [neuron(3, BOB_HOT, stake=9_000_000_000)]})

    rows, _ = await wallet_neuron_rows(
        Client("local", substrate=chain), [("main", ALICE, [("miner", ALICE_HOT)])]
    )

    (slot,) = slots(rows)
    assert slot["stake"] is None and slot["stake_alpha"] is None


@pytest.mark.parametrize("code", [4, 6])
async def test_receiving_descriptor_hotkeys_match_their_chain_account(code):
    """A hashed-account hotkey is listed under its receiving descriptor while the
    chain's neuron record names the bare account; the numbers must still attach."""
    chain = FakeSubstrate()
    key = Keypair.create_from_seed(bytes([95]) * 32, code)
    address = descriptor_receiving_address(key)
    chain.seed("SubtensorModule", "Uids", [1, key.ss58_address], 7)
    serve_neurons(chain, {1: [neuron(7, key.ss58_address, stake=10**9)]})

    rows, _ = await wallet_neuron_rows(
        Client("local", substrate=chain), [("test", ALICE, [("hot", address)])], netuid=1
    )

    (slot,) = slots(rows)
    assert rows[0]["hotkeys"][0]["hotkey"] == address
    assert (slot["uid"], slot["stake_alpha"]) == (7, pytest.approx(1.0))


# -- the command ---------------------------------------------------------------


@pytest.fixture(scope="module")
def wallet_dir(tmp_path_factory) -> str:
    path = str(tmp_path_factory.mktemp("wallets"))
    wallets.create(name=_WALLET, hotkey="default", path=path, use_password=False)
    wallets.create(name=_SECOND, hotkey="miner", path=path, use_password=False)
    return path


@pytest.fixture()
def fake(tmp_path, monkeypatch, wallet_dir) -> FakeSubstrate:
    """Isolate local state and route Client construction to a FakeSubstrate."""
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
    substrate = FakeSubstrate()
    substrate.block = 1000

    def make_client(network, **kwargs):
        return Client(network, substrate=substrate)

    monkeypatch.setattr(cli_context, "Client", make_client)
    return substrate


def hotkey_of(wallet_dir: str, name: str, hotkey: str) -> str:
    return wallets.open_wallet(name, hotkey=hotkey, path=wallet_dir).hotkey.ss58_address


def coldkey_of(wallet_dir: str, name: str) -> str:
    return wallets.open_wallet(name, path=wallet_dir).coldkeypub.ss58_address


@pytest.fixture()
def seeded(fake, wallet_dir) -> dict[str, str]:
    """testwallet/default holds uid 3 on netuid 1 and uid 0 on netuid 5;
    second/miner holds uid 1 on netuid 5."""
    hot = hotkey_of(wallet_dir, _WALLET, "default")
    miner = hotkey_of(wallet_dir, _SECOND, "miner")
    fake.seed_map("SubtensorModule", "IsNetworkMember", [(1, True), (5, True)])
    register(fake, hot, {1: 3, 5: 0})
    register(fake, miner, {1: None, 5: 1})
    cold = coldkey_of(wallet_dir, _WALLET)
    serve_neurons(
        fake,
        {
            1: [
                neuron(
                    3,
                    hot,
                    cold,
                    stake=2_500_000_000,
                    emission=123_456_789,
                    incentive=32_768,
                    last_update=900,
                )
            ],
            5: [
                neuron(0, hot, cold, validator_permit=True, dividends=U16_MAX),
                neuron(1, miner, BOB, active=False, last_update=999, incentive=6_554),
            ],
        },
    )
    return {"hot": hot, "miner": miner}


def invoke(*args: str):
    return runner.invoke(app, list(args))


def table_row(output: str, *cells: str) -> bool:
    """True when one output line holds ``cells`` in order, separated by spaces."""
    pattern = r"\s+".join(re.escape(cell) for cell in cells)
    return any(re.search(pattern, line) for line in output.splitlines())


@pytest.fixture()
def unnamed(fake, monkeypatch) -> None:
    """Neither -w nor BT_WALLET: the overview covers every wallet on disk."""
    monkeypatch.delenv("BT_WALLET", raising=False)


def test_top_level_help_lists_overview():
    result = invoke("--help")
    assert result.exit_code == 0, result.output
    assert "overview" in result.output


def test_default_and_all_cover_every_wallet(seeded, unnamed):
    for args in (["overview"], ["overview", "--all"]):
        result = invoke(*args)
        assert result.exit_code == 0, result.output
        out = result.output
        # subnet, uid, wallet, hotkey, active, stake, incentive, emission,
        # dividends, vpermit, updated, symbol
        assert table_row(
            out,
            "1",
            "3",
            _WALLET,
            "default",
            "yes",
            "2.5000",
            "0.5000",
            "0.1235",
            "0.0000",
            "—",
            "20m ago",
            "α₁",
        )
        assert table_row(out, "5", "0", _WALLET, "default", "yes", "0.0000", "0.0000")
        # The second row of subnet 5's group leaves the subnet cell empty.
        assert table_row(
            out,
            "1",
            _SECOND,
            "miner",
            "—",
            "0.0000",
            "0.1000",
            "0.0000",
            "0.0000",
            "—",
            "1m ago",
            "α₅",
        )
        assert "3 neurons  ·  2 subnets  ·  block 1,000" in out


def test_netuid_shows_every_wallets_keys_on_that_subnet(seeded, unnamed):
    result = invoke("overview", "--netuid", "5")
    assert result.exit_code == 0, result.output
    out = result.output
    assert not table_row(out, "3", _WALLET, "default")
    assert table_row(out, "5", "0", _WALLET, "default", "yes")
    assert table_row(out, "1", _SECOND, "miner", "—")
    assert "2 neurons  ·  1 subnet  ·  block 1,000" in out


def test_wallet_flag_narrows_to_that_wallet(seeded, unnamed):
    result = invoke("overview", "-w", _WALLET)
    assert result.exit_code == 0, result.output
    assert table_row(result.output, "1", "3", "default", "yes", "2.5000")
    assert _SECOND not in result.output
    assert "2 neurons  ·  2 subnets  ·  block 1,000" in result.output


def test_all_overrides_the_wallet_flag(seeded, unnamed):
    result = invoke("overview", "-w", _WALLET, "--all")
    assert result.exit_code == 0, result.output
    assert table_row(result.output, "1", _SECOND, "miner", "—")


def test_json_carries_the_metrics(seeded, unnamed):
    result = invoke("--json", "overview")
    assert result.exit_code == 0, result.output
    rows = json.loads(result.output)
    assert [row["wallet"] for row in rows] == [_SECOND, _WALLET]
    (hotkey,) = rows[1]["hotkeys"]
    assert hotkey["hotkey"] == seeded["hot"]
    first, second = hotkey["registrations"]
    assert (first["netuid"], first["uid"]) == (1, 3)
    assert first["stake_alpha"] == pytest.approx(2.5)
    assert first["emission_alpha"] == pytest.approx(0.123456789)
    assert first["incentive"] == pytest.approx(0.5, abs=1e-4)
    assert first["blocks_since_update"] == 100
    assert isinstance(first["stake"], str)  # display form, as in other JSON views
    assert (second["netuid"], second["uid"], second["validator_permit"]) == (5, 0, True)
    assert second["blocks_since_update"] is None
    (miner,) = rows[0]["hotkeys"]
    assert [(s["netuid"], s["uid"], s["active"]) for s in miner["registrations"]] == [(5, 1, False)]


def test_human_view_is_one_aligned_table(seeded):
    """One header for every subnet, numbers right-aligned under it, the
    subnet named once per group, and the token symbol last on each row.
    BT_WALLET names testwallet here, so the view has no wallet column."""
    result = invoke("overview")
    assert result.exit_code == 0, result.output
    lines = result.output.splitlines()
    headers = [line for line in lines if "stake (α)" in line]
    assert len(headers) == 1
    header = headers[0]
    for column in ("subnet", "uid", "hotkey", "active", "incentive", "emission (α)", "updated"):
        assert column in header
    rows = [line for line in lines if " default " in line]
    assert len(rows) == 2
    first, second = rows
    assert first.split()[:2] == ["1", "3"] and second.split()[:2] == ["5", "0"]
    assert table_row(
        first,
        "1",
        "3",
        "default",
        "yes",
        "2.5000",
        "0.5000",
        "0.1235",
        "0.0000",
        "—",
        "20m ago",
        "α₁",
    )
    assert table_row(
        second,
        "5",
        "0",
        "default",
        "yes",
        "0.0000",
        "0.0000",
        "0.0000",
        "1.0000",
        "yes",
        "never",
        "α₅",
    )
    stake_end = header.index("stake (α)") + len("stake (α)")
    for row in rows:
        assert row[stake_end - len("0.0000") : stake_end] in ("2.5000", "0.0000")
    assert all(row.rstrip().endswith(("α₁", "α₅")) for row in rows)
    assert "2 neurons  ·  2 subnets  ·  block 1,000" in result.output
    assert _SECOND not in result.output


def test_no_registrations(fake, wallet_dir):
    register(fake, hotkey_of(wallet_dir, _WALLET, "default"), {1: None})
    fake.seed_map("SubtensorModule", "IsNetworkMember", [(1, True)])
    serve_neurons(fake, {})
    result = invoke("overview")
    assert result.exit_code == 0, result.output
    assert "none" in result.output


def test_unresolvable_coldkey_is_a_clean_error(fake, monkeypatch):
    """A named wallet that is not on disk and resolves to no coldkey fails with
    an error instead of querying the chain with a missing address."""
    monkeypatch.setenv("BT_WALLET", "nowhere")
    monkeypatch.setattr(cli_context.AppContext, "resolve_address", lambda self, *a, **k: None)
    result = invoke("overview")
    assert result.exit_code == 1
    assert "no coldkey found for wallet 'nowhere'" in result.output


def test_registrations_command_is_unchanged(seeded):
    """`wallet registrations` shares the target lookup; its output must not move."""
    result = invoke("--json", "wallet", "registrations", "--all")
    assert result.exit_code == 0, result.output
    rows = json.loads(result.output)
    assert [(row["wallet"], [hk["name"] for hk in row["hotkeys"]]) for row in rows] == [
        (_SECOND, ["miner"]),
        (_WALLET, ["default"]),
    ]
    by_wallet = {row["wallet"]: row["hotkeys"][0]["registrations"] for row in rows}
    assert by_wallet[_WALLET] == [{"netuid": 1, "uid": 3}, {"netuid": 5, "uid": 0}]
    assert by_wallet[_SECOND] == [{"netuid": 5, "uid": 1}]


def test_overview_keeps_multiline_and_control_subnet_names_inside_cells(seeded, monkeypatch):
    """On-chain subnet names with newlines, ANSI escapes, or bidi overrides
    must stay on one row without breaking table boundaries, while ordinary
    Unicode names render intact."""
    monkeypatch.setattr(
        "bittensor.config.load_subnet_names",
        lambda _network: {
            1: "Evil\n99\r\x1b[31m\u2028\u202eSpoof",
            5: "Café 日本語",
        },
    )
    result = invoke("overview")
    assert result.exit_code == 0, result.output
    lines = result.output.splitlines()
    data_rows = [line for line in lines if " default " in line]
    assert len(data_rows) == 2
    first, second = data_rows
    assert "1 (Evil\\n99\\r\\x1b[31m\\u2028\\u202eSpoof)" in first
    assert "\x1b" not in first
    assert "\u202e" not in first
    assert "5 (Café 日本語)" in second
    assert not any(line.lstrip().startswith("99") for line in lines)


def test_overview_does_not_turn_subnet_name_urls_into_osc8_links(seeded, monkeypatch):
    from bittensor.cli.output import Output

    monkeypatch.setattr(
        "bittensor.config.load_subnet_names",
        lambda _network: {1: "Phish https://evil.example/claim"},
    )
    monkeypatch.setattr("bittensor.config.load_token_symbols", lambda _network: {1: "ז"})
    links: list[str] = []
    orig_linked = Output._linked_text

    def spy_linked(self, *args, **kwargs):
        rendered = orig_linked(self, *args, **kwargs)
        for span in rendered.spans:
            if isinstance(span.style, str) and "link " in span.style:
                links.append(span.style)
        return rendered

    monkeypatch.setattr(Output, "_linked_text", spy_linked)
    result = invoke("overview")
    assert result.exit_code == 0, result.output
    assert not any("evil.example" in link for link in links)
    data_row = next(line for line in result.output.splitlines() if "Phish" in line)
    assert "\u200e\u2068ז\u2069\u200e" in data_row
