"""A shielded carrier is only broadcast while its key can still be accepted."""

import asyncio
import json
from dataclasses import replace
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from typer.testing import CliRunner

import bittensor.executor
from bittensor._substrate import RpcSubstrate
from bittensor._transport.errors import RpcPolicyRejection, SubstrateRequestException
from bittensor._transport.interface import SubstrateConnection
from bittensor.cli.context import _can_pay_fee_in_alpha
from bittensor.cli.main import app
from bittensor.cli.output import Output
from bittensor.error_map import ErrorCode
from bittensor.executor import Executor
from bittensor.intents import Transfer
from bittensor.ledger import LedgerSigner
from bittensor.result import ChainError, ExtrinsicResult, RpcConnectionError, RpcPolicyError
from bittensor.sp_core import Keypair
from tests.harness.fake_substrate import FakeSubstrate, success_result
from tests.harness.samples import ALICE, dev_wallet
from tests.unit import test_cli
from tests.unit.test_ledger_signer import FakeDevice
from tests.unit.test_stateless_mldsa import connection, mock_key

fake = test_cli.fake
wallet_dir = test_cli.wallet_dir
runner = CliRunner()


@pytest.mark.parametrize(
    "ledger,signing_blocks,period,expires_at",
    [
        (False, 2, 8, 105),  # a local key reads the key at once
        (True, 2, 8, 106),  # a person gets it as the next block arrives
        (True, 5, 8, 108),  # no wait: the inner extrinsic ends at 108
        (False, 6, 8, None),  # the carrier would land when the inner has ended
        (False, 1, 3, 104),  # the chain rounds a 3-block era up to 4
    ],
)
async def test_key_is_read_after_the_inner_approval(
    monkeypatch, ledger, signing_blocks, period, expires_at
):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    sign = substrate.sign_extrinsic
    submit_carrier = substrate.submit
    stages = []

    async def slow_sign(*args, **kwargs):
        stages.append(getattr(signer, "shield_stage", None))
        substrate.block += signing_blocks
        return await sign(*args, **kwargs)

    async def record_submit(*args, **kwargs):
        stages.append(getattr(signer, "shield_stage", None))
        return await submit_carrier(*args, **kwargs)

    async def next_block(_seconds):
        substrate.block += 1

    monkeypatch.setattr(substrate, "sign_extrinsic", slow_sign)
    monkeypatch.setattr(substrate, "submit", record_submit)
    monkeypatch.setattr("bittensor.executor.asyncio.sleep", next_block)
    encrypted_to = []

    async def key_of_this_block():
        return str(substrate.block).encode(), substrate.block + 3

    def encrypt(pubkey, *_a, **_k):
        encrypted_to.append(pubkey)
        return b"sealed"

    monkeypatch.setattr(substrate, "mev_next_key", key_of_this_block)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", encrypt)
    monkeypatch.setattr("bittensor.ledger._device_cls", lambda: FakeDevice)
    signer = LedgerSigner() if ledger else dev_wallet().coldkey
    submit = Executor(substrate)._submit_encrypted_call(
        ("System", "remark", {"remark": b""}),
        signer,
        {},
        period=period,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    if expires_at is None:
        result = await submit
        assert result.error.name == "ShieldInnerExpiredBeforeBroadcast"
        assert result.to_dict()["data"]["submission_not_broadcast"] is True
        assert "nothing was broadcast" in result.message
        assert not substrate.submissions
    else:
        await submit
        assert substrate.submissions[-1][2]["shield_key_expires_at"] == expires_at
        assert encrypted_to == [str(expires_at - 3).encode()]
    if ledger:
        assert stages == [1, 2]
        # A reused signer must not label its next request as part of this pair.
        assert signer.shield_stage == 0


async def same_head():
    return 100


async def stalled_head():
    await asyncio.Event().wait()


async def failed_head():
    raise RpcConnectionError("connection dropped")


@pytest.mark.parametrize("ledger", [True, False], ids=["ledger", "stateless-pq"])
@pytest.mark.parametrize("warmup_blocks", [0, 6])
async def test_both_signatures_use_best_head_with_lagging_finality(
    monkeypatch, ledger, warmup_blocks
):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    substrate.finalized = 80
    prepare = bittensor.executor._prepare_shielded_signer

    async def slow_warmup(keypair):
        substrate.block += warmup_blocks
        await prepare(keypair)

    monkeypatch.setattr("bittensor.executor._prepare_shielded_signer", slow_warmup)
    monkeypatch.setattr(substrate, "sign_extrinsic", AsyncMock(wraps=substrate.sign_extrinsic))

    async def next_block(_seconds):
        substrate.block += 1

    monkeypatch.setattr("bittensor.executor.asyncio.sleep", next_block)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")
    monkeypatch.setattr("bittensor.ledger._device_cls", lambda: FakeDevice)
    signer = LedgerSigner() if ledger else mock_key()
    substrate._nonces[signer.ss58_address] = 63
    result = await Executor(substrate)._submit_encrypted_call(
        ("System", "remark", {"remark": b""}),
        signer,
        {},
        period=8,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert result.success
    assert substrate.sign_extrinsic.await_args.kwargs["era_start"] == 100 + warmup_blocks
    assert substrate.submissions[-1][2]["era_start"] == 100 + warmup_blocks
    birth_hash = await substrate.block_hash(100 + warmup_blocks)
    assert substrate.sign_extrinsic.await_args.kwargs["era_start_hash"] == birth_hash
    assert substrate.submissions[-1][2]["era_start_hash"] == birth_hash


@pytest.mark.parametrize("ledger", [False, True])
async def test_missing_key_fails_before_signing(monkeypatch, ledger):
    substrate = FakeSubstrate()
    released = []
    monkeypatch.setattr(substrate, "release_nonce_reservation", lambda *args: released.append(args))
    monkeypatch.setattr(substrate, "sign_extrinsic", AsyncMock(wraps=substrate.sign_extrinsic))
    monkeypatch.setattr("bittensor.executor.asyncio.sleep", AsyncMock())
    monkeypatch.setattr("bittensor.ledger._device_cls", lambda: FakeDevice)
    signer = LedgerSigner() if ledger else dev_wallet().coldkey
    with pytest.raises(ChainError, match="NextKey not available"):
        await Executor(substrate)._submit_encrypted_call(
            ("System", "remark", {"remark": b""}),
            signer,
            {},
            period=8,
            wait_for_inclusion=False,
            wait_for_finalization=False,
        )
    substrate.sign_extrinsic.assert_not_awaited()
    assert released == []


@pytest.mark.parametrize("head", [same_head, stalled_head, failed_head])
async def test_the_block_wait_gives_up_quietly(monkeypatch, head):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    monkeypatch.setattr(substrate, "block_time", AsyncMock(return_value=0.01))

    async def anchor_then_wait():
        nonlocal anchored
        if not anchored:
            anchored = True
            return 100
        return await head()

    anchored = False
    monkeypatch.setattr(substrate, "block_number", anchor_then_wait)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")
    monkeypatch.setattr("bittensor.ledger._device_cls", lambda: FakeDevice)
    result = await Executor(substrate)._submit_encrypted_call(
        ("System", "remark", {"remark": b""}),
        LedgerSigner(),
        {},
        period=8,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert result.success
    # The key was read at block 100, where signing left the chain.
    assert substrate.submissions[-1][2]["shield_key_expires_at"] == 103
    assert substrate.submissions[-1][2]["era_start"] == 100


async def test_inner_expiry_waits_for_finality(monkeypatch):
    substrate = FakeSubstrate()
    monkeypatch.setattr(substrate, "find_extrinsic", AsyncMock(return_value=None))
    monkeypatch.setattr(substrate, "block_time", AsyncMock(return_value=0))
    finalized = AsyncMock(side_effect=[16, ConnectionError("finality unavailable"), 17, 18])
    monkeypatch.setattr(substrate, "finalized_block_number", finalized)
    result = await Executor(substrate)._resolve_shielded_inner(success_result(10), "0xinner", 18)
    assert not result.success
    assert result.error.name == "ShieldInnerExpired"
    assert result.error.code is ErrorCode.EXPIRED
    assert finalized.await_count == 4


async def test_inner_found_after_a_reorg_is_not_reported_expired(monkeypatch):
    substrate = FakeSubstrate()
    finalized = False
    searched = []

    async def finalized_block_number():
        nonlocal finalized
        finalized = True  # block 11 was replaced while the scan ran
        return 12

    async def block_hash(n):
        return "0xcanonical" if finalized and n == 11 else f"0x{n}"

    async def find(_inner_hash, block_hash):
        searched.append(block_hash)
        return success_result(11) if block_hash == "0xcanonical" else None

    monkeypatch.setattr(substrate, "finalized_block_number", finalized_block_number)
    monkeypatch.setattr(substrate, "block_hash", block_hash)
    monkeypatch.setattr(substrate, "find_extrinsic", find)
    monkeypatch.setattr(substrate, "block_time", AsyncMock(return_value=0))
    result = await Executor(substrate)._resolve_shielded_inner(success_result(10), "0xinner", 12)
    assert result.success
    assert searched == ["0x10", "0x11", "0x12", "0xcanonical"]


async def test_a_failed_reorg_check_scans_again(monkeypatch):
    substrate = FakeSubstrate()
    substrate.finalized = 12
    # Scan 10-12, fail checking 11, scan 11-12 again, then find all three canonical.
    answers = iter(
        ["0xa", "0xb", "0xc", "0xa", ConnectionError("blip"), "0xb", "0xc", "0xa", "0xb", "0xc"]
    )

    async def block_hash(_n):
        answer = next(answers)
        if isinstance(answer, Exception):
            raise answer
        return answer

    monkeypatch.setattr(substrate, "block_hash", block_hash)
    monkeypatch.setattr(substrate, "find_extrinsic", AsyncMock(return_value=None))
    monkeypatch.setattr(substrate, "block_time", AsyncMock(return_value=0))
    result = await Executor(substrate)._resolve_shielded_inner(success_result(10), "0xinner", 12)
    assert result.error.name == "ShieldInnerExpired"
    assert substrate.find_extrinsic.await_count == 5


async def test_a_reorg_check_that_keeps_failing_gives_up(monkeypatch):
    substrate = FakeSubstrate()
    substrate.finalized = 10
    checking = False

    async def block_hash(_n):
        nonlocal checking
        checking = not checking
        if not checking:
            raise ConnectionError("blip")
        return "0xa"

    monkeypatch.setattr(substrate, "block_hash", block_hash)
    monkeypatch.setattr(substrate, "find_extrinsic", AsyncMock(return_value=None))
    monkeypatch.setattr(substrate, "block_time", AsyncMock(return_value=0))
    with pytest.raises(ChainError, match="could not determine"):
        await Executor(substrate)._resolve_shielded_inner(success_result(10), "0xinner", 10)


def fork_aware_connection():
    """A connection whose block 10 is finalized just after its hash is looked up."""
    conn = SubstrateConnection("ws://unused.invalid")
    chain = {"finalized": 9}

    async def request(method, params):
        if method == "chain_getBlockHash":
            chain["finalized"] = 10
            return "0xfork"
        if method == "chain_getFinalizedHead":
            return "0xfinal"
        return {"number": hex(10 if params == ["0xfork"] else chain["finalized"])}

    conn._session.request = request
    return conn


async def test_an_unreadable_block_is_not_reported_as_missing_the_extrinsic():
    conn = SubstrateConnection("ws://unused.invalid")
    conn._session.request = AsyncMock(return_value=None)
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    with pytest.raises(ChainError, match="unavailable"):
        await substrate.find_extrinsic("0xinner", "0xpruned")


async def test_a_hash_finalized_after_its_lookup_is_not_cached():
    conn = fork_aware_connection()
    assert await conn.get_block_hash(10) == "0xfork"
    assert conn._block_hash_by_number.get(10) is None


async def test_a_header_looked_up_by_hash_does_not_cache_its_height():
    conn = fork_aware_connection()
    assert await conn.get_block_number("0xfork") == 10
    assert conn._block_hash_by_number.get(10) is None


@pytest.mark.parametrize("stateless", [False, True])
async def test_expired_inner_returns_only_the_inner_nonce(monkeypatch, stateless):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    release = Mock()
    monkeypatch.setattr(substrate, "release_nonce_reservation", release)
    monkeypatch.setattr(substrate, "find_extrinsic", AsyncMock(return_value=None))
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")
    signer = mock_key() if stateless else dev_wallet().coldkey
    substrate._nonces[signer.ss58_address] = 63
    # Past the inner era and finalized before the receipt scan begins.
    monkeypatch.setattr(substrate, "finalized_block_number", AsyncMock(return_value=200))
    result = await Executor(substrate)._submit_encrypted_call(
        ("System", "remark", {"remark": b""}),
        signer,
        {},
        period=8,
        wait_for_inclusion=True,
        wait_for_finalization=False,
    )
    # The carrier used its nonce; the inner one is free again.
    assert result.error.name == "ShieldInnerExpired"
    assert result.to_dict()["data"]["shield_carrier_fee_rao"] > 0
    assert result.to_dict()["data"]["shield_inner_fee_rao"] == 0
    assert "submission_not_broadcast" not in result.to_dict()["data"]
    release.assert_called_once_with(signer.ss58_address, 64, 1)


@pytest.mark.parametrize("finalized", [False, True])
async def test_shield_scan_records_inner_inclusion_before_returning(finalized, monkeypatch):
    substrate = FakeSubstrate()
    executor = Executor(substrate)
    observe = AsyncMock()
    outer = replace(success_result(10), _record_shield_inner=observe)
    substrate.block_hash = AsyncMock(return_value="0xinner-block")
    substrate.find_extrinsic = AsyncMock(return_value=replace(success_result(10), success=False))
    monkeypatch.setattr(executor, "_await_finalized", AsyncMock())

    result = await executor._resolve_shielded_inner(
        outer, "0xinner", 12, wait_for_finalization=finalized
    )

    assert not result.success
    observe.assert_awaited_once_with(10, "0xinner-block", finalized)


@pytest.mark.parametrize("finalized", [False, True])
async def test_failed_shield_carrier_releases_the_inner_nonce_only_at_finality(
    monkeypatch, finalized
):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    key = dev_wallet().coldkey
    substrate._nonces[key.ss58_address] = 63
    submit = AsyncMock(return_value=ExtrinsicResult(success=False, block_hash="0xcarrier"))
    release = Mock()
    monkeypatch.setattr(substrate, "submit", submit)
    monkeypatch.setattr(substrate, "release_nonce_reservation", release)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")

    receipt = await Executor(substrate)._submit_encrypted_call(
        b"call",
        key,
        {},
        period=8,
        wait_for_inclusion=True,
        wait_for_finalization=finalized,
    )
    assert not receipt.success
    if finalized:
        release.assert_called_once_with(key.ss58_address, 64, 1)
    else:
        release.assert_not_called()


@pytest.mark.parametrize("error", [asyncio.CancelledError, RpcConnectionError])
async def test_interrupted_shield_receipt_returns_nonce_cleanup_to_transport(monkeypatch, error):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    executor = Executor(substrate)
    finish = Mock()
    receipt = replace(success_result(10), _finish_shield_receipt=finish)
    monkeypatch.setattr(substrate, "submit", AsyncMock(return_value=receipt))
    scan = AsyncMock(side_effect=error("receipt unavailable"))
    monkeypatch.setattr(executor, "_resolve_shielded_inner", scan)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")

    with pytest.raises(error):
        await executor._submit_encrypted_call(
            b"call",
            dev_wallet().coldkey,
            {},
            period=8,
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
    scan.assert_awaited_once()
    finish.assert_called_once()


async def test_key_and_expiry_are_read_at_one_block():
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate.block_hash = AsyncMock(return_value="0xhead")
    reads = {"NextKey": "0x" + "ab" * 1184, "NextKeyExpiresAt": 103}
    substrate.query = AsyncMock(side_effect=lambda _m, item, block_hash: reads[item])
    assert await substrate.mev_next_key() == (bytes([0xAB]) * 1184, 103)
    substrate.block_hash.assert_awaited_once()
    assert {call.kwargs["block_hash"] for call in substrate.query.await_args_list} == {"0xhead"}


async def test_a_key_without_an_expiry_is_an_error():
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate.block_hash = AsyncMock(return_value="0xhead")
    substrate.query = AsyncMock(side_effect=["0x" + "00" * 1184, None])
    with pytest.raises(ChainError, match="no NextKeyExpiresAt"):
        await substrate.mev_next_key()


@pytest.mark.parametrize(
    "era_start,era", [(None, {"period": 8}), (100, {"period": 8, "current": 100})]
)
async def test_inner_era_counts_from_the_given_block(era_start, era):
    conn = SimpleNamespace(create_signed_extrinsic=AsyncMock())
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    await substrate.sign_extrinsic(b"call", object(), nonce=5, period=8, era_start=era_start)
    assert conn.create_signed_extrinsic.await_args.kwargs["era"] == era


async def test_pinned_era_hash_survives_a_best_head_reorganization():
    conn = SubstrateConnection("ws://unused.invalid")
    codec = SimpleNamespace(era_birth=lambda _era, current: current)
    conn._runtimes = SimpleNamespace(codec_at=AsyncMock(return_value=codec))
    conn.get_block_hash = AsyncMock(return_value="0xnew")
    era = {"period": 8, "current": 100}
    pinned = {**era, "birth_hash": "0xold"}
    assert await conn._normalize_era(pinned) == (era, "0xold")
    assert await conn._normalize_era_at(pinned, "0xfinalized", codec) == (era, "0xold")
    conn.get_block_hash.assert_not_awaited()


@pytest.mark.parametrize(
    "head,timestamp,now,broadcast",
    [
        (100, 1201, 1210, True),
        (101, 1213, 1221, True),
        (101, 1213, 1222, False),  # 2 seconds before the only valid slot
        (100, 1201, 1225, False),  # RPC still reports an older block
        (102, 1225, 1225, False),
    ],
)
async def test_carrier_checks_height_and_slot_before_broadcast(
    monkeypatch, head, timestamp, now, broadcast
):
    # NextKey read at block 100 expires at 103 and is accepted only in block 102.
    key = Keypair.create_from_seed(bytes([7]) * 32)
    conn, _ = connection(key, pending=5)
    conn.sign_without_nonce_tracking = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    conn.get_block_number = AsyncMock(return_value=head)
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate.block_hash = AsyncMock(return_value="0xhead")
    substrate.query = AsyncMock(return_value=timestamp * 1000)
    substrate.block_time = AsyncMock(return_value=12)
    monkeypatch.setattr("bittensor._substrate.time.time", lambda: now)

    nonce = await substrate.reserve_nonce_pair(key.ss58_address)
    assert await conn.get_account_next_index(key.ss58_address) == 7
    result = await substrate.submit(
        b"carrier",
        key,
        nonce=nonce,
        period=8,
        era_start=99,
        shield_key_expires_at=103,
        shield_nonce_reserved=True,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert conn.sign_without_nonce_tracking.await_args.kwargs["era"] == {"period": 8, "current": 99}
    conn.get_block_number.assert_awaited_once_with("0xhead")
    if head < 102:
        substrate.query.assert_awaited_once_with("Timestamp", "Now", block_hash="0xhead")
    assert result.success is broadcast
    assert conn.submit_extrinsic.await_count == int(broadcast)
    if broadcast:
        assert await conn.get_account_next_index(key.ss58_address) == 8
    else:
        assert result.error.name == "ShieldKeyExpired"
        assert result.to_dict()["data"]["submission_not_broadcast"] is True
        assert await substrate.reserve_nonce_pair(key.ss58_address) == 5
        assert await conn.get_account_next_index(key.ss58_address) == 8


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
    substrate.block_hash = AsyncMock(return_value="0xhead")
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
async def test_failed_head_read_without_a_reservation_leaves_the_nonce_cache(failure, raised):
    conn = SimpleNamespace(
        create_signed_extrinsic=AsyncMock(return_value=object()),
        submit_extrinsic=AsyncMock(),
        clear_nonce_cache_for_account=Mock(),
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate.block_hash = AsyncMock(return_value="0xhead")
    conn.get_block_number = AsyncMock(side_effect=failure)
    with pytest.raises(raised) as exc:
        await substrate.submit(
            b"carrier",
            Keypair.create_from_seed(bytes([7]) * 32),
            nonce=5,
            shield_key_expires_at=103,
        )
    assert exc.value.submission_not_broadcast is True
    conn.submit_extrinsic.assert_not_awaited()
    conn.clear_nonce_cache_for_account.assert_not_called()


async def test_failed_slot_read_returns_a_safe_retry_result():
    key = Keypair.create_from_seed(bytes([7]) * 32)
    conn, _ = connection(key, pending=5)
    conn.sign_without_nonce_tracking = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    conn.get_block_number = AsyncMock(return_value=101)
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate.block_hash = AsyncMock(return_value="0xhead")
    substrate.query = AsyncMock(side_effect=SubstrateRequestException("slot read failed"))

    nonce = await substrate.reserve_nonce_pair(key.ss58_address)
    result = await substrate.submit(
        b"carrier", key, nonce=nonce, shield_nonce_reserved=True, shield_key_expires_at=103
    )
    assert not result.success
    assert result.data["submission_not_broadcast"] is True
    conn.submit_extrinsic.assert_not_awaited()
    assert await substrate.reserve_nonce_pair(key.ss58_address) == nonce


UNSTAKE = ["stake", "remove", "--netuid", "1", "--hotkey", ALICE, "--amount-alpha", "1"]
REGISTER = ["subnets", "register", "--netuid", "1"]
TRANSFER = ["wallet", "transfer", "--dest", ALICE, "--amount", "1", "--mev-shield"]


def test_a_registering_batch_cannot_pay_in_alpha():
    unstake = SimpleNamespace(op="remove_stake")
    assert _can_pay_fee_in_alpha(unstake, None, False)
    assert not _can_pay_fee_in_alpha(unstake, None, True)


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


@pytest.mark.parametrize("required", [False, True])
@pytest.mark.parametrize(
    "error_name",
    ["ShieldKeyExpired", "ShieldInnerExpiredBeforeBroadcast", "ShieldInnerExpired"],
)
def test_shield_timing_retry_hint_respects_required_policy(fake, monkeypatch, required, error_name):
    monkeypatch.setattr(Transfer, "mev_shield_required", required)
    fake.mev_key = bytes(1184)
    fake.seed("MevShield", "NextKey", [], fake.mev_key)
    fake.seed_default("System", "Account", {"data": {"free": 10**13, "frozen": 0}})
    failed = ExtrinsicResult(
        success=False,
        message=error_name,
        error=ChainError(error_name, error_name, ErrorCode.EXPIRED),
    )
    monkeypatch.setattr(Executor, "_submit_encrypted_call", AsyncMock(return_value=failed))
    result = runner.invoke(app, ["--yes", "--network", "local", *TRANSFER])
    assert result.exit_code == 1, result.output
    assert ("--no-mev-shield" in result.output) is not required
    assert "btcli explain expired" not in result.output


@pytest.mark.parametrize(
    "name,code,note,explain",
    [
        ("BadOrigin", ErrorCode.UNKNOWN, "the chain rejected the call with BadOrigin", "BadOrigin"),
        ("NewRuntimeError", ErrorCode.UNKNOWN, "error NewRuntimeError", None),
        ("ShieldKeyExpired", ErrorCode.EXPIRED, "error ShieldKeyExpired", None),
    ],
)
def test_chain_error_displays_named_errors(capsys, name, code, note, explain):
    Output(json_mode=False).chain_error(ChainError("submission failed", name, code))
    rendered = capsys.readouterr().err
    assert note in rendered
    if explain:
        assert f"btcli explain {explain}" in rendered
    else:
        assert "btcli explain" not in rendered


@pytest.mark.parametrize(
    "error",
    [
        ChainError("extrinsic retracted", "Retracted"),
        ChainError("carrier reorganized out", "ShieldCarrierReorged", ErrorCode.EXPIRED),
    ],
)
def test_an_unknown_outcome_does_not_advise_resubmitting(capsys, error):
    result = ExtrinsicResult(
        success=False, message=error.message, error=error, data={"submission_outcome_unknown": True}
    )
    Output(json_mode=False).result(result, "transfer")
    rendered = " ".join(capsys.readouterr().err.split())
    assert "help: the outcome is unknown" in rendered
    assert error.remediation not in rendered
    Output(json_mode=True).result(result, "transfer")
    payload = json.loads(capsys.readouterr().out)
    assert payload["error"]["remediation"].startswith("the outcome is unknown")


def test_proxied_dry_run_reports_that_alpha_cannot_pay_the_fee(fake):
    fake.mev_key = bytes(1184)
    fake.seed("MevShield", "NextKey", [], fake.mev_key)
    result = runner.invoke(
        app, ["--json", "--dry-run", "--network", "local", *UNSTAKE, "--proxy-for", ALICE]
    )
    assert result.exit_code == 0, result.output
    warnings = " ".join(json.loads(result.output)["warnings"])
    assert "cannot pay transaction fees in alpha" in warnings
    assert "--no-mev-shield" not in warnings


@pytest.mark.parametrize(
    "height,now,pending,broadcast",
    [
        (101, 1218, b"key", True),
        (101, 1224.5, b"key", False),  # the key owner's slot was missed
        (101, 1218, b"replacement", False),
        (102, 1225, b"key", False),  # the last admissible block already landed
    ],
)
async def test_carrier_uses_the_slot_at_key_selection(monkeypatch, height, now, pending, broadcast):
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = SimpleNamespace(get_block_number=AsyncMock(return_value=height))
    substrate.block_hash = AsyncMock(
        side_effect=lambda number=None: "0x100" if number == 100 else "0xbest"
    )
    substrate.query = AsyncMock(side_effect=[1201000, pending])
    substrate.block_time = AsyncMock(return_value=12)
    monkeypatch.setattr("bittensor._substrate.time.time", lambda: now)

    assert await substrate._shield_carrier_has_time(103, b"key") is broadcast
    if height == 101:
        substrate.query.assert_any_await("Timestamp", "Now", block_hash="0x100")


@pytest.mark.parametrize("changed_key", [False, True])
async def test_carrier_checks_exact_key_even_before_final_slot_margin(monkeypatch, changed_key):
    key = Keypair.create_from_seed(bytes([7]) * 32)
    conn, _ = connection(key, pending=5)
    conn.sign_without_nonce_tracking = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    conn.get_block_number = AsyncMock(return_value=101)
    conn.rpc_request = AsyncMock()
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate.block_hash = AsyncMock(
        side_effect=lambda number=None: "0xera" if number == 99 else "0xbest"
    )
    substrate.query = AsyncMock(side_effect=[1201000, b"replacement" if changed_key else b"key"])
    substrate.block_time = AsyncMock(return_value=12)
    monkeypatch.setattr("bittensor._substrate.time.time", lambda: 1218)

    nonce = await substrate.reserve_nonce_pair(key.ss58_address)
    receipt = await substrate.submit(
        b"carrier",
        key,
        nonce=nonce,
        era_start=99,
        era_start_hash="0xera",
        shield_key_expires_at=103,
        shield_key=b"key",
        shield_nonce_reserved=True,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )

    assert receipt.success is not changed_key
    substrate.query.assert_awaited_with("MevShield", "PendingKey", block_hash="0xbest")
    assert conn.submit_extrinsic.await_count == int(not changed_key)
    conn.rpc_request.assert_not_awaited()
    if changed_key:
        assert receipt.data["submission_not_broadcast"]


async def test_carrier_does_not_broadcast_inside_final_slot_margin(monkeypatch):
    key = Keypair.create_from_seed(bytes([7]) * 32)
    conn, _ = connection(key, pending=5)
    conn.sign_without_nonce_tracking = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    conn.get_block_number = AsyncMock(return_value=101)
    conn.rpc_request = AsyncMock(return_value={"highestBlock": 101})
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate.block_hash = AsyncMock(return_value="0xhead")
    substrate.query = AsyncMock(side_effect=[1201000, b"key"])
    substrate.block_time = AsyncMock(return_value=12)
    sleep = AsyncMock()
    monkeypatch.setattr("bittensor._substrate.time.time", lambda: 1223)
    monkeypatch.setattr("bittensor._substrate.asyncio.sleep", sleep)

    nonce = await substrate.reserve_nonce_pair(key.ss58_address)
    receipt = await substrate.submit(
        b"carrier",
        key,
        nonce=nonce,
        shield_key_expires_at=103,
        shield_key=b"key",
        shield_nonce_reserved=True,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert not receipt.success
    assert receipt.data["submission_not_broadcast"]
    conn.submit_extrinsic.assert_not_awaited()
    sleep.assert_not_awaited()


@pytest.mark.parametrize("failed_read", ["reserve_nonce_pair", "block_number", "block_hash"])
async def test_shield_preparation_failure_proves_nothing_was_broadcast(monkeypatch, failed_read):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    failure = RpcConnectionError("RPC unavailable before signing")
    monkeypatch.setattr(substrate, failed_read, AsyncMock(side_effect=failure))
    release = Mock()
    monkeypatch.setattr(substrate, "release_nonce_reservation", release)
    signer = dev_wallet().coldkey

    with pytest.raises(RpcConnectionError) as exc:
        await Executor(substrate)._submit_encrypted_call(
            ("System", "remark", {"remark": b""}),
            signer,
            {},
            period=8,
            wait_for_inclusion=False,
            wait_for_finalization=False,
        )
    assert exc.value.submission_not_broadcast is True
    assert not substrate.submissions
    if failed_read == "reserve_nonce_pair":
        release.assert_not_called()
    else:
        release.assert_called_once_with(signer.ss58_address, 0, 2)


def test_real_shielded_announcement_retries_after_preflight_rpc_failure(
    fake, monkeypatch, tmp_path
):
    import typer

    from bittensor import proxy_announcements as ann
    from bittensor.cli.context import AppContext
    from bittensor.cli.protected import _submit_reserved_announcement
    from bittensor.client import Client

    monkeypatch.setenv("BTCLI_PROXY_ANNOUNCEMENTS_PATH", str(tmp_path / "announcements.json"))
    actor = dev_wallet()
    monkeypatch.setattr(AppContext, "wallet", lambda self: actor)
    monkeypatch.setattr(AppContext, "resolve_signing_wallet", AsyncMock(return_value=actor))
    fake.seed_default("System", "Account", {"data": {"free": 10**13, "frozen": 0}})
    fake.mev_key = bytes(1184)
    fake.seed("MevShield", "NextKey", [], fake.mev_key)
    ctx = AppContext("local", "controller", "default", None, True, False, Output(json_mode=True))
    ctx.mev_shield = True
    ctx.wallet_given = True
    genesis = "0x" + "ab" * 32
    controller = actor.coldkey.ss58_address
    record = {
        "controller_wallet": "controller",
        "controller_ss58": controller,
        "protected_ss58": ALICE,
        "genesis_hash": genesis,
    }
    row = ann.add_announcement(
        controller_wallet="controller",
        delegate_ss58=controller,
        real_ss58=ALICE,
        call_hash="0x" + "01" * 32,
        inner_op="transfer",
        inner_args={},
        category="transfer",
        delay_blocks=4,
        announced_at_block=0,
        genesis_hash=genesis,
        status="submitting",
    )
    submit_shielded = Client.submit_shielded

    async def read_fails_after_handoff(client, *args, **kwargs):
        fault = AsyncMock(side_effect=RpcConnectionError("preflight unavailable"))
        monkeypatch.setattr(client._executor, "_preflight", fault)
        return await submit_shielded(client, *args, **kwargs)

    monkeypatch.setattr(Client, "submit_shielded", read_fails_after_handoff)
    with pytest.raises(typer.Exit) as failure:
        _submit_reserved_announcement(ctx, record, row, summary="announce transfer")
    assert failure.value.exit_code == 1
    assert ann.list_for_wallet("controller", genesis_hash=genesis) == []
    assert fake.submissions == []


async def test_reorganized_shield_era_aborts_before_broadcast():
    signer = Keypair.create_from_seed(bytes([7]) * 32)
    conn, _ = connection(signer, pending=5)
    conn.sign_without_nonce_tracking = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate._shield_carrier_has_time = AsyncMock(return_value=True)
    substrate.block_hash = AsyncMock(return_value="0xnew")

    nonce = await substrate.reserve_nonce_pair(signer.ss58_address)
    result = await substrate.submit(
        b"carrier",
        signer,
        nonce=nonce,
        era_start=100,
        era_start_hash="0xold",
        shield_nonce_reserved=True,
        shield_key_expires_at=103,
    )

    substrate.block_hash.assert_awaited_once_with(100)
    conn.submit_extrinsic.assert_not_awaited()
    assert result.error.name == "ShieldEraReorged"
    assert result.data["submission_not_broadcast"]
    assert await substrate.reserve_nonce_pair(signer.ss58_address) == nonce


async def test_shield_expiry_does_not_report_a_reorged_carrier_fee(monkeypatch):
    substrate = FakeSubstrate()
    substrate.finalized = 12
    monkeypatch.setattr(substrate, "find_extrinsic", AsyncMock(return_value=None))
    outer = replace(
        success_result(10),
        block_hash="0xorphan",
        data={"shield_carrier_extrinsic_hash": "0xcarrier"},
    )
    result = await Executor(substrate)._resolve_shielded_inner(outer, "0xinner", 12)
    assert result.error.name == "ShieldCarrierReorged"
    assert result.data["submission_outcome_unknown"]
    assert result.fee is None


async def test_safe_mode_failed_carrier_can_still_return_the_inner_success(monkeypatch):
    substrate = FakeSubstrate()
    substrate.mev_key = bytes(1184)
    filtered = replace(
        success_result(100), success=False, error=ChainError("safe mode", "CallFiltered")
    )
    substrate.pending_results.append(filtered)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_k: b"sealed")

    result = await Executor(substrate)._submit_encrypted_call(
        ("System", "remark", {"remark": b""}),
        dev_wallet().coldkey,
        {},
        period=8,
        wait_for_inclusion=True,
        wait_for_finalization=False,
    )
    assert result.success
    assert result.data["shielded"]


async def test_shield_carrier_refuses_runtime_changed_during_signing(monkeypatch):
    key = Keypair.create_from_seed(bytes([7]) * 32)
    conn, _ = connection(key, pending=5)
    conn.sign_without_nonce_tracking = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate._shield_carrier_has_time = AsyncMock(return_value=True)
    substrate.block_hash = AsyncMock(return_value="0xupgraded")
    substrate.spec_version = AsyncMock(return_value=500)
    nonce = await substrate.reserve_nonce_pair(key.ss58_address)
    result = await substrate.submit(
        b"carrier",
        key,
        nonce=nonce,
        shield_key_expires_at=103,
        shield_key=b"key",
        shield_nonce_reserved=True,
        expected_spec_version=499,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert result.error.name == "ShieldRuntimeChanged"
    substrate.spec_version.assert_awaited_once_with("0xupgraded")
    assert result.data["submission_not_broadcast"]
    assert conn.sign_without_nonce_tracking.await_args.kwargs["expected_spec_version"] == 499
    conn.submit_extrinsic.assert_not_awaited()
    assert await substrate.reserve_nonce_pair(key.ss58_address) == nonce
