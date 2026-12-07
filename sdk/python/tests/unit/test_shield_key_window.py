"""A shielded carrier is only broadcast while its key can still be accepted."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from typer.testing import CliRunner

from bittensor._substrate import RpcSubstrate
from bittensor._transport.errors import RpcPolicyRejection
from bittensor.cli.main import app
from bittensor.executor import Executor
from bittensor.ledger import LedgerSigner
from bittensor.result import ChainError, ExtrinsicResult, RpcPolicyError
from bittensor.sp_core import Keypair
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE, dev_wallet
from tests.unit import test_cli
from tests.unit.test_ledger_signer import FakeDevice
from tests.unit.test_stateless_mldsa import connection, mock_key

fake = test_cli.fake
wallet_dir = test_cli.wallet_dir
runner = CliRunner()


@pytest.mark.parametrize("ledger,read_at", [(False, 2), (True, 3)])
async def test_key_is_read_after_the_inner_approval(monkeypatch, ledger, read_at):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    sign = substrate.sign_extrinsic

    async def slow_sign(*args, **kwargs):
        substrate.block += 2
        return await sign(*args, **kwargs)

    async def blocks(*, finalized=False):
        while True:
            yield {"header": {"number": substrate.block}}
            substrate.block += 1

    monkeypatch.setattr(substrate, "sign_extrinsic", slow_sign)
    monkeypatch.setattr(substrate, "blocks", blocks)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")
    monkeypatch.setattr("bittensor.ledger._device_cls", lambda: FakeDevice)
    start = substrate.block
    await Executor(substrate)._submit_encrypted_call(
        ("System", "remark", {"remark": b""}),
        LedgerSigner() if ledger else dev_wallet().coldkey,
        {},
        period=8,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    # A person gets the key as the next block arrives, so the whole window.
    assert substrate.submissions[-1][2]["shield_key_expires_at"] == start + read_at + 3


@pytest.mark.parametrize(
    "ledger,missing", [(False, "NextKey not available"), (True, "subscription ended")]
)
async def test_missing_key_after_the_inner_approval_returns_both_nonces(
    monkeypatch, ledger, missing
):
    substrate = FakeSubstrate()
    released = []

    async def no_blocks(*, finalized=False):
        return
        yield

    monkeypatch.setattr(substrate, "release_nonce_reservation", lambda *args: released.append(args))
    monkeypatch.setattr(substrate, "blocks", no_blocks)
    monkeypatch.setattr("bittensor.executor.asyncio.sleep", AsyncMock())
    monkeypatch.setattr("bittensor.ledger._device_cls", lambda: FakeDevice)
    signer = LedgerSigner() if ledger else dev_wallet().coldkey
    with pytest.raises(ChainError, match=missing):
        await Executor(substrate)._submit_encrypted_call(
            ("System", "remark", {"remark": b""}),
            signer,
            {},
            period=8,
            wait_for_inclusion=False,
            wait_for_finalization=False,
        )
    assert released == [(signer.ss58_address, 0, 2)]


async def test_key_and_expiry_are_read_at_one_block():
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate.block_hash = AsyncMock(return_value="0xhead")
    reads = {"NextKey": "0x" + "ab" * 1184, "NextKeyExpiresAt": 103}
    substrate.query = AsyncMock(side_effect=lambda _m, item, block_hash: reads[item])
    assert await substrate.mev_next_key() == (bytes([0xAB]) * 1184, 103)
    substrate.block_hash.assert_awaited_once()
    assert {call.kwargs["block_hash"] for call in substrate.query.await_args_list} == {"0xhead"}


@pytest.mark.parametrize("head,broadcast", [(100, True), (101, True), (102, False)])
async def test_carrier_is_not_broadcast_once_the_key_expired(head, broadcast):
    # NextKey read at block 100 expires at 103 and is accepted only in block 102.
    conn = SimpleNamespace(
        create_signed_extrinsic=AsyncMock(return_value=object()),
        submit_extrinsic=AsyncMock(),
        clear_nonce_cache_for_account=Mock(),
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    conn.get_block_number = AsyncMock(return_value=head)
    result = await substrate.submit(
        b"carrier",
        Keypair.create_from_seed(bytes([7]) * 32),
        nonce=5,
        shield_key_expires_at=103,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert result.success is broadcast
    assert conn.submit_extrinsic.await_count == int(broadcast)
    # Nothing reached the pool, so the next submission must not skip the nonce.
    assert conn.clear_nonce_cache_for_account.call_count == int(not broadcast)
    if not broadcast:
        assert result.error.name == "ShieldKeyExpired"


@pytest.mark.parametrize("head", [102, asyncio.CancelledError()])
async def test_expired_carrier_returns_only_its_own_reservation(head):
    key = mock_key()
    conn, _ = connection(key, pending=63)
    snapshot = await conn.prepare_hashed_snapshot(key, reserve_nonces=True)
    assert await conn._nonces.next_for(key.ss58_address) == 65
    conn.create_signed_extrinsic = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    conn.get_block_number = AsyncMock(side_effect=[head])
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    submit = substrate.submit(
        b"carrier", key, hashed_signing_snapshot=snapshot, shield_key_expires_at=103
    )
    if isinstance(head, BaseException):
        with pytest.raises(asyncio.CancelledError):
            await submit
    else:
        assert (await submit).error.name == "ShieldKeyExpired"
    conn.submit_extrinsic.assert_not_awaited()
    # 65 is still pending from the concurrent submission.
    assert [await conn._nonces.next_for(key.ss58_address) for _ in range(3)] == [63, 64, 66]


@pytest.mark.parametrize(
    "failure,raised",
    [
        (OSError("connection lost"), ChainError),
        (RpcPolicyRejection("rate limited", status_code=429), RpcPolicyError),
        (asyncio.CancelledError(), asyncio.CancelledError),
    ],
)
async def test_failed_head_read_after_signing_returns_the_nonce(failure, raised):
    conn = SimpleNamespace(
        create_signed_extrinsic=AsyncMock(return_value=object()),
        submit_extrinsic=AsyncMock(),
        clear_nonce_cache_for_account=Mock(),
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    conn.get_block_number = AsyncMock(side_effect=failure)
    with pytest.raises(raised):
        await substrate.submit(
            b"carrier",
            Keypair.create_from_seed(bytes([7]) * 32),
            nonce=5,
            shield_key_expires_at=103,
        )
    conn.submit_extrinsic.assert_not_awaited()
    conn.clear_nonce_cache_for_account.assert_called_once()


UNSTAKE = ["stake", "remove", "--netuid", "1", "--hotkey", ALICE, "--amount-alpha", "1"]
REGISTER = ["subnets", "register", "--netuid", "1"]
TRANSFER = ["wallet", "transfer", "--dest", ALICE, "--amount", "1", "--mev-shield"]


@pytest.mark.parametrize(
    "command,error,active,hint",
    [
        (UNSTAKE, "Payment", True, True),
        ([*UNSTAKE, "--mev-shield"], "Payment", True, True),
        (UNSTAKE, "Invalid", True, False),
        (UNSTAKE, "Payment", False, False),
        (REGISTER, "Payment", True, False),
        (TRANSFER, "Payment", True, False),
    ],
)
def test_unshielded_retry_is_suggested_only_where_the_bare_call_pays_in_alpha(
    fake, monkeypatch, command, error, active, hint
):
    if active:
        fake.mev_key = bytes(1184)
        fake.seed("MevShield", "NextKey", [], fake.mev_key)
    fake.seed_default("System", "Account", {"data": {"free": 10**13, "frozen": 0}})
    failed = ExtrinsicResult(success=False, message=error, error=ChainError(error, error))
    monkeypatch.setattr(Executor, "_submit_encrypted_call", AsyncMock(return_value=failed))
    monkeypatch.setattr(fake, "submit", AsyncMock(return_value=failed))
    result = runner.invoke(app, ["--yes", "--network", "local", *command])
    assert result.exit_code == 1, result.output
    assert ("--no-mev-shield" in result.output) is hint
