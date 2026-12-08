"""The swap-check read recognizes the runtime's destination-and-policy V2 commitment."""

from __future__ import annotations

import asyncio
from hashlib import blake2b
from types import SimpleNamespace

import pytest

from bittensor.client import Client
from bittensor.sp_core import Keypair, ss58_decode
from tests.conftest import golden_codec
from tests.harness.fake_substrate import FakeSubstrate


def _runtime_v2_commitment(destination, import_source_policies):
    # Rust coldkey_swap_v2_announcement_hash hashes the SCALE tuple
    # (&[u8; 22], &AccountId32, bool): fixed bytes have no compact length prefix.
    encoded = golden_codec().encode(
        "([u8; 22], AccountId32, bool)",
        [list(b"coldkey-swap-v2-policy"), destination, import_source_policies],
    )
    assert len(encoded) == 55
    return "0x" + blake2b(encoded, digest_size=32).hexdigest()


@pytest.fixture
def v2_setup():
    controller = Keypair.create_from_seed(bytes([141]) * 32, 1).ss58_address
    pure = Keypair.create_from_seed(bytes([143]) * 32, 1).ss58_address
    storage = FakeSubstrate()
    chain = SimpleNamespace(
        controller=controller,
        pure=pure,
        storage=storage,
        client=Client("local", substrate=storage),
    )

    def seed_swap(*, committed_policy=False, stored_policy=False):
        commitment = _runtime_v2_commitment(pure, committed_policy)
        storage.seed("SubtensorModule", "ColdkeySwapAnnouncements", [controller], (200, commitment))
        storage.seed("SubtensorModule", "ColdkeySwapV2PolicySnapshots", [controller], stored_policy)

    chain.seed_swap = seed_swap
    return chain


def test_coldkey_swap_read_preserves_false_policy_snapshot(v2_setup):
    chain = v2_setup
    chain.seed_swap(committed_policy=False, stored_policy=False)

    announcement = asyncio.run(
        chain.client.read("coldkey_swap_announcement", coldkey_ss58=chain.controller)
    )

    assert announcement["import_source_policies"] is False
    assert announcement["new_coldkey_hash"] == _runtime_v2_commitment(chain.pure, False)


@pytest.mark.parametrize("explicit_snapshot", [False, True])
def test_coldkey_swap_read_pins_commitment_and_policy_to_one_block(
    v2_setup, monkeypatch, explicit_snapshot
):
    chain = v2_setup
    chain.seed_swap(committed_policy=False, stored_policy=False)
    chain.storage.block = 100
    queries = []
    query = chain.storage.query

    async def advancing_head(module, item, params=None, block_hash=None):
        queries.append((item, block_hash))
        chain.storage.block += 1
        return await query(module, item, params, block_hash)

    monkeypatch.setattr(chain.storage, "query", advancing_head)

    async def read():
        view = await chain.client.at(50) if explicit_snapshot else chain.client
        return await view.read("coldkey_swap_announcement", coldkey_ss58=chain.controller)

    announcement = asyncio.run(read())

    assert announcement["import_source_policies"] is False
    assert {item for item, _hash in queries} == {
        "ColdkeySwapAnnouncements",
        "ColdkeySwapDisputes",
        "ColdkeySwapV2PolicySnapshots",
    }
    assert {block_hash for _item, block_hash in queries} == {
        f"0x{(50 if explicit_snapshot else 100):064x}",
    }


def test_coldkey_swap_read_supports_runtime_without_policy_snapshot_metadata(v2_setup):
    chain = v2_setup
    storage = FakeSubstrate()
    legacy_hash = "0x" + blake2b(bytes(ss58_decode(chain.pure)), digest_size=32).hexdigest()
    storage.seed(
        "SubtensorModule", "ColdkeySwapAnnouncements", [chain.controller], (200, legacy_hash)
    )
    storage.missing_storage.add(("SubtensorModule", "ColdkeySwapV2PolicySnapshots"))
    client = Client("local", substrate=storage)

    announcement = asyncio.run(
        client.read("coldkey_swap_announcement", coldkey_ss58=chain.controller)
    )

    assert announcement["import_source_policies"] is None
    assert announcement["new_coldkey_hash"] == legacy_hash
    assert announcement["execute_block"] == 200


def test_policy_snapshot_rpc_failure_is_not_treated_as_absent_metadata(v2_setup, monkeypatch):
    chain = v2_setup
    chain.seed_swap(committed_policy=False, stored_policy=False)
    query = chain.storage.query

    async def failed_snapshot(module, item, params=None, block_hash=None):
        if item == "ColdkeySwapV2PolicySnapshots":
            raise OSError("policy snapshot RPC unavailable")
        return await query(module, item, params, block_hash)

    monkeypatch.setattr(chain.storage, "query", failed_snapshot)

    with pytest.raises(OSError, match="policy snapshot RPC unavailable"):
        asyncio.run(chain.client.read("coldkey_swap_announcement", coldkey_ss58=chain.controller))


def test_swap_check_does_not_offer_a_disputed_swap_as_executable(tmp_path, monkeypatch):
    from typer.testing import CliRunner

    from bittensor.cli import context
    from bittensor.cli.main import app

    monkeypatch.setenv("BTCLI_CONFIG", str(tmp_path / "config.json"))
    chain = FakeSubstrate()
    monkeypatch.setattr(context, "Client", lambda network, **kw: Client(network, substrate=chain))

    async def read(self, name, **params):
        assert name == "coldkey_swap_announcement"
        return {
            "execute_block": chain.block - 10,
            "new_coldkey_hash": "0x" + "11" * 32,
            "disputed": True,
            "dispute_block": chain.block - 5,
            "recovery_locked": False,
        }

    monkeypatch.setattr(Client, "read", read)
    owner = Keypair.create_from_seed(bytes([142]) * 32, 1).ss58_address

    result = CliRunner().invoke(app, ["--json", "wallet", "swap-check", "--coldkey", owner])

    assert result.exit_code == 0, result.output
    assert "no, disputed until root resets it" in result.output
