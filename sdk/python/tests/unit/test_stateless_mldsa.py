"""Standard MS signs direct calls without recipient or signer registration."""

import asyncio
from dataclasses import replace
from hashlib import blake2b
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import bittensor_core
import pytest

from bittensor._substrate import RpcSubstrate
from bittensor._transport.contract import HashedSigningSnapshot, SignedExtrinsic
from bittensor._transport.errors import ExtrinsicSubmissionRejected, SubstrateRequestException
from bittensor._transport.extrinsics import (
    SHIELD_ENCRYPTION_OVERHEAD,
    FinalizedNonceEvidence,
    NonceCache,
    NonceInclusion,
    hashed_proof_length,
)
from bittensor._transport.interface import SubstrateConnection
from bittensor.cli.wallet_addresses import address_fields, check_registration
from bittensor.executor import Executor, _is_transient
from bittensor.hashed import with_recipient_registration
from bittensor.intents import Transfer
from bittensor.mldsa_signing import prepare_mldsa_extrinsic, sign_prepared_mldsa
from bittensor.receiving import receiving_address
from bittensor.result import ChainError, ExtrinsicResult
from bittensor.sp_core import (
    PQ_PROFILES,
    Keypair,
    is_stateless_pq,
    pq_lengths,
    requires_registration,
)
from bittensor.wallet import Wallet
from tests.conftest import golden_codec
from tests.unit.test_mldsa_accounts import GENESIS, Codec
from tests.unit.test_mldsa_signing import OfflineCodec


def mock_key(crypto_type=8):
    off_curve_account = bytes([5]) * 32
    key = SimpleNamespace(
        crypto_type=crypto_type,
        public_key=off_curve_account,
        ss58_address=bittensor_core.ss58_encode(off_curve_account),
        hashed_descriptor=bytes((2, PQ_PROFILES[crypto_type])) + bytes([7]) * 64,
    )
    public_length, signature_length = pq_lengths(crypto_type)
    proof = (
        key.public_key
        + key.hashed_descriptor[:2]
        + bytes(8 + public_length)
        + bytes([7]) * 64
        + bytes(signature_length)
    )
    key.sign_hashed = Mock(return_value=proof)
    key.at_generation = Mock(return_value=key)
    return key


def connection(key, *, enabled=True, profiles=bytes([4, 5, 6, 7, 8, 9]), pending=13):
    codec = Codec()
    codec.constant = Mock(return_value=profiles)
    conn = SubstrateConnection("ws://unused.invalid")
    conn._runtimes = SimpleNamespace(codec_at=AsyncMock(return_value=codec))
    conn.get_chain_finalised_head = AsyncMock(return_value="0xfinalized")
    conn.genesis_hash = AsyncMock(return_value=GENESIS)
    conn._nonces = NonceCache(SimpleNamespace(request=AsyncMock(return_value=pending)))

    async def query(pallet, item, params=None, *, block_hash):
        assert block_hash == "0xfinalized"
        if (pallet, item) == ("AdminUtils", "HashedAccountsEnabled"):
            return enabled
        assert (pallet, item) == ("System", "Account"), "registration must never be queried"
        assert params == [key.ss58_address]
        return {"nonce": 3}

    conn.query = AsyncMock(side_effect=query)
    return conn, codec


@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_stateless_signer_queues_native_nonces_without_authority_reads(
    crypto_type,
):
    key = mock_key(crypto_type)
    conn, codec = connection(key)
    await conn.create_signed_extrinsic(b"first", key)
    assert codec.nonce == 13
    await conn.create_signed_extrinsic(b"second", key)
    assert codec.nonce == 14
    assert all(call.args[0] == 0 for call in key.at_generation.call_args_list)
    assert all(
        call.args[:2] == ("AdminUtils", "HashedAccountsEnabled")
        for call in conn.query.call_args_list
    )
    assert len(codec.proof) == hashed_proof_length(crypto_type)


@pytest.mark.parametrize("enabled,profiles", [(False, bytes([4, 5])), (True, bytes([4]))])
@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_disabled_or_old_runtime_rejects_before_private_signing(
    crypto_type, enabled, profiles
):
    key = mock_key(crypto_type)
    conn, _ = connection(key, enabled=enabled, profiles=profiles)
    with pytest.raises(SubstrateRequestException):
        await conn.create_signed_extrinsic(b"call", key)
    key.at_generation.assert_not_called()
    key.sign_hashed.assert_not_called()
    assert conn._nonces._nonces == {}


@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_shield_pair_reserves_nonces_and_keeps_generation_zero(
    crypto_type,
):
    key = mock_key(crypto_type)
    conn, codec = connection(key, pending=63)
    snapshot = await conn.prepare_hashed_snapshot(key, reserve_nonces=True)
    assert (snapshot.nonce, snapshot.generation) == (63, 0)
    await conn.create_signed_extrinsic(
        b"inner", key, nonce=64, hashed_generation_offset=1, hashed_signing_snapshot=snapshot
    )
    assert codec.nonce == 64
    await conn.create_signed_extrinsic(b"outer", key, nonce=63, hashed_signing_snapshot=snapshot)
    assert codec.nonce == 63
    await conn.create_signed_extrinsic(b"following", key)
    assert codec.nonce == 65
    assert all(call.args[0] == 0 for call in key.at_generation.call_args_list)


async def test_concurrent_nonce_reservations_cannot_split_shield_pair():
    cache = NonceCache(SimpleNamespace(request=AsyncMock(return_value=63)))
    first, second = await asyncio.gather(cache.reserve("account", 2), cache.reserve("account"))
    assert (first, second) == (63, 65)


async def test_explicit_lower_nonce_cannot_reclaim_pending_shield_inner():
    cache = NonceCache(SimpleNamespace(request=AsyncMock(return_value=63)))
    assert await cache.reserve("account", 2) == 63
    cache.pin("account", 63)
    assert await cache.reserve("account") == 65


@pytest.mark.parametrize("failure", ["sign", "pool", "disconnect"])
@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_rpc_shield_failure_preserves_other_local_reservations(crypto_type, failure):
    key = mock_key(crypto_type)
    conn, _ = connection(key, pending=63)
    snapshot = await conn.prepare_hashed_snapshot(key, reserve_nonces=True)
    assert await conn._nonces.next_for(key.ss58_address) == 65
    conn.create_signed_extrinsic = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    if failure == "sign":
        conn.create_signed_extrinsic.side_effect = ValueError("signing refused")
    elif failure == "pool":
        conn.submit_extrinsic.side_effect = ExtrinsicSubmissionRejected("Invalid Transaction")
    else:
        conn.submit_extrinsic.side_effect = OSError("connection lost")
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    if failure == "pool":
        result = await substrate.submit(b"call", key, hashed_signing_snapshot=snapshot)
        assert not result.success
    else:
        with pytest.raises(ChainError):
            await substrate.submit(b"call", key, hashed_signing_snapshot=snapshot)
    # A connection loss cannot establish that the hidden inner was abandoned.
    assert await conn._nonces.next_for(key.ss58_address) == (66 if failure == "disconnect" else 63)


@pytest.mark.parametrize("concurrent", [False, True])
async def test_shield_retry_reuses_expired_inner_nonce_without_skipping_gap(concurrent):
    session = SimpleNamespace(request=AsyncMock(return_value=63))
    cache = NonceCache(session)
    assert await cache.reserve("account", 2) == 63
    if concurrent:
        assert await cache.reserve("account") == 65
    cache.release("account", 63, 2)
    session.request.return_value = 64
    if concurrent:
        with pytest.raises(ValueError, match="nonce gap"):
            await cache.reserve("account", 2)
        assert await cache.reserve("account") == 64
        assert await cache.reserve("account", 2) == 66
    else:
        assert await cache.reserve("account", 2) == 64
        assert await cache.reserve("account") == 66


@pytest.mark.parametrize(
    "failure",
    [
        "RPC session closed",
        "connection lost while waiting for a subscription",
        {"error": {"code": 1013, "message": "Transaction Already Imported"}},
    ],
)
@pytest.mark.parametrize("accepted_watch", [False, True])
@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_shield_unknown_rpc_result_keeps_hidden_inner_nonce(
    crypto_type, monkeypatch, failure, accepted_watch
):
    key = mock_key(crypto_type)
    conn, _ = connection(key, pending=63)
    conn.create_signed_extrinsic = AsyncMock(return_value=SignedExtrinsic(b"carrier", "0xcarrier"))
    error = SubstrateRequestException(failure)
    conn._session = SimpleNamespace(subscribe=AsyncMock())
    if accepted_watch:
        from tests.unit.test_submission_admission import Watch

        conn._session.subscribe.return_value = Watch(error=error)
    else:
        conn._session.subscribe.side_effect = error
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    substrate.mev_next_key = AsyncMock(return_value=(bytes(1184), 3))
    substrate._shield_carrier_has_time = AsyncMock(return_value=True)
    conn.get_block_number = AsyncMock(return_value=0)
    substrate.block_hash = AsyncMock(return_value=GENESIS)
    substrate.sign_extrinsic = AsyncMock(return_value=(b"inner", "0xinner"))
    substrate.compose = AsyncMock(return_value=b"outer")
    monkeypatch.setattr(
        "bittensor.executor._core.encrypt_mlkem768", lambda *_args, **_kwargs: b"ciphertext"
    )
    result = await Executor(substrate)._submit_encrypted_call(
        b"call", key, {}, period=8, wait_for_inclusion=True, wait_for_finalization=True
    )
    assert not result.success
    # The node knows the carrier but cannot see the encrypted inner yet.
    conn._nonces._session.request.return_value = 64
    assert await conn._nonces.next_for(key.ss58_address) == 65
    assert result.data["submission_outcome_unknown"] is True
    assert not _is_transient(replace(result, message="Priority is too low"))


@pytest.mark.parametrize("failure", ["sign", "pool", "disconnect"])
@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_ordinary_fixed_failure_preserves_concurrent_shield_pair(crypto_type, failure):
    key = mock_key(crypto_type)
    conn, _ = connection(key, pending=63)
    await conn.prepare_hashed_snapshot(key, reserve_nonces=True)
    conn.create_signed_extrinsic = AsyncMock(return_value=object())
    conn.submit_extrinsic = AsyncMock()
    if failure == "sign":
        conn.create_signed_extrinsic.side_effect = ValueError("signing refused")
    elif failure == "pool":
        conn.submit_extrinsic.side_effect = ExtrinsicSubmissionRejected("Invalid Transaction")
    else:
        conn.submit_extrinsic.side_effect = OSError("connection lost")
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    if failure == "pool":
        result = await substrate.submit(b"call", key)
        assert not result.success
    else:
        with pytest.raises(ChainError):
            await substrate.submit(b"call", key)
    assert conn.create_signed_extrinsic.call_args.kwargs["nonce"] == 65
    assert await conn._nonces.next_for(key.ss58_address) == (66 if failure == "disconnect" else 65)


@pytest.mark.parametrize("multisig", [False, True])
@pytest.mark.parametrize("failure", ["sign", "pool", "disconnect"])
async def test_classical_failure_releases_only_its_nonce(multisig, failure):
    key = Keypair.create_from_uri("//Alice")
    conn, _ = connection(key, pending=63)
    assert await conn.reserve_nonces(key.ss58_address, 2) == 63

    async def sign(*_args, nonce, **_kwargs):
        assert nonce == 65
        assert await conn.get_account_next_index(key.ss58_address) == 66
        if failure == "sign":
            raise ChainError("signing refused")
        return object()

    conn.sign_without_nonce_tracking = AsyncMock(side_effect=sign)
    conn.create_multisig_extrinsic = AsyncMock(side_effect=sign)
    conn.submit_extrinsic = AsyncMock(
        side_effect=(
            ExtrinsicSubmissionRejected("Invalid Transaction")
            if failure == "pool"
            else OSError("connection lost")
        )
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    async def submit():
        if multisig:
            return await substrate.submit_multisig(b"call", key, object())
        return await substrate.submit(b"call", key)

    if failure == "pool":
        assert not (await submit()).success
    else:
        with pytest.raises(ChainError):
            await submit()

    if failure != "disconnect":
        assert await conn.get_account_next_index(key.ss58_address) == 65
    assert await conn.get_account_next_index(key.ss58_address) == 67


@pytest.mark.parametrize("stateless", [False, True])
@pytest.mark.parametrize("existing_pin", [False, True])
@pytest.mark.parametrize("failure", ["sign", "pool", "disconnect"])
async def test_explicit_nonce_releases_only_a_new_pin(stateless, existing_pin, failure):
    key = mock_key() if stateless else Keypair.create_from_uri("//Alice")
    conn, _ = connection(key, pending=63)
    if existing_pin:
        assert await conn.reserve_nonces(key.ss58_address, 2) == 63

    async def sign(*_args, nonce, **_kwargs):
        assert nonce == 63
        assert await conn.get_account_next_index(key.ss58_address) == (65 if existing_pin else 64)
        if failure == "sign":
            raise ValueError("signing refused")
        return object()

    conn.sign_without_nonce_tracking = AsyncMock(side_effect=sign)
    conn.submit_extrinsic = AsyncMock(
        side_effect=(
            ExtrinsicSubmissionRejected("Invalid Transaction")
            if failure == "pool"
            else OSError("connection lost")
        )
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    if failure == "pool":
        assert not (await substrate.submit(b"call", key, nonce=63)).success
    else:
        with pytest.raises(ChainError):
            await substrate.submit(b"call", key, nonce=63)

    next_free = 66 if existing_pin else 65
    expected_nonce = next_free if existing_pin or failure == "disconnect" else 63
    assert await conn.get_account_next_index(key.ss58_address) == expected_nonce


async def test_explicit_nonce_can_release_a_gap_below_a_higher_pin():
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=63)
    assert await conn.pin_unreserved_nonce(address, 64)
    conn.sign_without_nonce_tracking = AsyncMock(side_effect=ValueError("signing refused"))
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    with pytest.raises(ChainError, match="signing refused"):
        await substrate.submit(b"call", key, nonce=63)

    assert await conn.get_account_next_index(address) == 63
    assert await conn.get_account_next_index(address) == 65


async def test_unwatched_contiguous_reservations_use_one_high_water_mark():
    request = AsyncMock(return_value=0)
    cache = NonceCache(SimpleNamespace(request=request))
    for nonce in range(512):
        request.return_value = nonce
        assert await cache.next_for("account") == nonce
    assert cache._gaps == {}
    assert not await cache.pin_if_unreserved("account", 511)


@pytest.mark.parametrize("explicit", [False, True])
async def test_unwatched_submissions_prune_finalized_gaps_without_releasing_pins(explicit):
    request = AsyncMock(return_value=0)
    finalized_nonce = AsyncMock(return_value=(0, 0))
    cache = NonceCache(SimpleNamespace(request=request), finalized_nonce)
    for observed in range(0, 512, 5):
        request.return_value = observed
        finalized_nonce.return_value = (observed, max(0, observed - 10))
        if explicit:
            assert await cache.pin_if_unreserved("account", observed + 4)
        else:
            assert await cache.next_for("account") == observed
        assert len(cache._gaps.get("account", ())) <= 20
    finalized_nonce.assert_awaited()
    assert not await cache.pin_if_unreserved("account", observed + (4 if explicit else 0))


async def test_automatic_reservation_recovers_nonce_after_an_external_pool_eviction():
    request = AsyncMock(return_value=64)
    cache = NonceCache(SimpleNamespace(request=request))
    assert await cache.next_for("account") == 64
    cache.release("account", 64, 1)
    assert await cache.reserve("account", 2) == 64

    request.return_value = 63
    with pytest.raises(ValueError, match="abandoned nonce gap"):
        await cache.reserve("account", 2)
    assert await cache.next_for("account") == 63
    assert await cache.next_for("account") == 66


async def test_automatic_submissions_fill_gaps_before_reusing_a_released_explicit_pin():
    request = AsyncMock(return_value=63)
    cache = NonceCache(SimpleNamespace(request=request))
    assert await cache.pin_if_unreserved("account", 66)
    assert await cache.pin_if_unreserved("account", 67)
    cache.release("account", 66, 1)

    assert await cache.reserve("account", 2) == 63
    assert await cache.reserve("account", 2) == 65
    assert await cache.next_for("account") == 68


@pytest.mark.parametrize("replacement_outcome", ["unknown", "rejected", "immortal"])
async def test_explicit_replacement_keeps_nonce_until_all_broadcast_eras_expire(
    replacement_outcome,
):
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=63)
    finalized_height = AsyncMock(return_value=105)
    conn._nonces = NonceCache(conn._nonces._session, finalized_height=finalized_height)
    replacement_deadline = None if replacement_outcome == "immortal" else 113
    conn.sign_without_nonce_tracking = AsyncMock(
        side_effect=[
            SignedExtrinsic(b"original", "0x1", address, 63, mortal_era_deadline=105),
            SignedExtrinsic(
                b"replacement", "0x2", address, 63, mortal_era_deadline=replacement_deadline
            ),
        ]
    )
    conn.submit_extrinsic = AsyncMock(
        side_effect=[
            SubstrateRequestException("connection lost"),
            ExtrinsicSubmissionRejected("Invalid Transaction")
            if replacement_outcome == "rejected"
            else SubstrateRequestException("connection lost"),
        ]
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    assert not (await substrate.submit(b"original", key)).success
    assert not (await substrate.submit(b"replacement", key, nonce=63)).success
    assert await conn.get_account_next_index(address) == (
        63 if replacement_outcome == "rejected" else 64
    )
    if replacement_outcome != "rejected":
        finalized_height.return_value = 113
        assert await conn.get_account_next_index(address) == (
            65 if replacement_outcome == "immortal" else 63
        )


async def test_shield_retry_reclaims_an_expired_pair_overlapping_the_first_available_nonce():
    request = AsyncMock(return_value=63)
    finalized_height = AsyncMock(return_value=104)
    cache = NonceCache(SimpleNamespace(request=request), finalized_height=finalized_height)
    assert await cache.next_for("account") == 63
    assert await cache.reserve("account", 2) == 64
    cache.track_mortal_submission("account", 64, 2, 105).finish()
    cache.release("account", 63, 1)

    with pytest.raises(ValueError, match="abandoned nonce gap"):
        await cache.reserve("account", 2)
    finalized_height.return_value = 105
    assert await cache.reserve("account", 2) == 63
    assert await cache.next_for("account") == 65


@pytest.mark.parametrize("finalized", [False, True])
async def test_inclusion_evidence_survives_a_newer_nonce_reservation(finalized):
    request = AsyncMock(return_value=3)
    finalized_state = AsyncMock(
        side_effect=lambda _address, receipts: FinalizedNonceEvidence(
            canonical=(receipts[0], 105, 0)
        )
    )
    cache = NonceCache(SimpleNamespace(request=request), finalized_inclusion=finalized_state)
    cache.pin("account", 2)
    cache.track_mortal_submission("account", 2, 1, 105).finish()
    watch_token = cache.token("account")
    account_token = cache.account_token("account")
    assert await cache.next_for("account") == 3
    assert await cache.next_for("account") == 4
    cache.release("account", 3, 1)

    await cache.included(
        "account",
        2,
        watch_token,
        account_token=account_token,
        finalized=finalized,
        block_number=100,
        block_hash="0xoriginal",
    )
    request.return_value = 0
    assert [await cache.next_for("account") for _ in range(5)] == [0, 1, 2, 3, 5]


@pytest.mark.parametrize("watched_to_finality", [False, True])
async def test_orphaned_receipt_cannot_hide_an_earlier_finalized_inclusion(watched_to_finality):
    request = AsyncMock(return_value=3)

    async def finalized_state(_address, receipts):
        assert [receipt.block_hash for receipt in receipts] == ["0xfork", "0xfinal"]
        return FinalizedNonceEvidence(("0xfork",), (receipts[1], 105, 0))

    cache = NonceCache(SimpleNamespace(request=request), finalized_inclusion=finalized_state)
    cache.pin("account", 2)
    cache.track_mortal_submission("account", 2, 1, 105).finish()
    token = cache.token("account")
    account_token = cache.account_token("account")
    assert await cache.next_for("account") == 3
    await cache.included(
        "account",
        2,
        token,
        account_token=account_token,
        finalized=watched_to_finality,
        block_number=100,
        block_hash="0xfinal",
    )
    await cache.included(
        "account",
        3,
        cache.token("account"),
        account_token=account_token,
        block_number=101,
        block_hash="0xfork",
    )

    request.return_value = 0
    assert [await cache.next_for("account") for _ in range(4)] == [0, 1, 2, 4]


async def test_finalized_inclusion_allows_nonce_reset_after_account_reaping():
    request = AsyncMock(return_value=3)
    finalized_height = AsyncMock(return_value=104)
    inclusion_state = AsyncMock(return_value=FinalizedNonceEvidence())
    cache = NonceCache(
        SimpleNamespace(request=request),
        finalized_height=finalized_height,
        finalized_inclusion=inclusion_state,
    )
    cache.pin("account", 2)
    cache.track_mortal_submission("account", 2, 1, 105).finish()

    await cache.included(
        "account", 2, cache.token("account"), block_number=100, block_hash="0xoriginal"
    )
    request.return_value = 0
    assert await cache.next_for("account") == 3

    inclusion_state.side_effect = lambda _address, receipts: FinalizedNonceEvidence(
        canonical=(receipts[0], 104, 0)
    )
    assert await cache.next_for("account") == 0
    assert await cache.next_for("account") == 1
    request.return_value = 2
    finalized_height.return_value = 105
    assert await cache.next_for("account") == 2
    assert await cache.next_for("account") == 4


@pytest.mark.parametrize("late_receipt", [False, True])
async def test_higher_reservation_can_prove_a_second_nonce_reset(late_receipt):
    request = AsyncMock(return_value=3)
    finalized_height = 105

    async def finalized_state(_address, receipts):
        for receipt in receipts:
            if receipt.block_number <= finalized_height:
                return FinalizedNonceEvidence(canonical=(receipt, finalized_height, 0))
        return FinalizedNonceEvidence()

    cache = NonceCache(SimpleNamespace(request=request), finalized_inclusion=finalized_state)
    cache.pin("account", 2)
    cache.track_mortal_submission("account", 2, 1, 105).finish()
    token = cache.token("account")
    account_token = cache.account_token("account")
    assert await cache.next_for("account") == 3
    cache.track_mortal_submission("account", 3, 1, 110).finish()
    second_token = cache.token("account")
    second_tracking = cache.receipt_tokens("account", 3)
    await cache.included(
        "account", 2, token, account_token=account_token, block_number=100, block_hash="0xfirst"
    )

    async def receive_second():
        await cache.included(
            "account",
            3,
            second_token,
            account_token=account_token,
            receipt_tokens=second_tracking,
            block_number=106,
            block_hash="0xsecond",
        )

    if not late_receipt:
        await receive_second()
    request.return_value = 0
    assert await cache.next_for("account") == 0
    cache.track_mortal_submission("account", 0, 1, 120).finish()
    if late_receipt:
        await receive_second()
    finalized_height = 115
    assert await cache.next_for("account") == 1
    assert await cache.next_for("account") == 2
    assert await cache.next_for("account") == 3


async def test_account_reaping_does_not_reopen_a_nonce_with_signing_in_progress(monkeypatch):
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=0)
    request = conn._nonces._session.request
    account_state = AsyncMock(return_value=(100, 2))
    conn._nonces = NonceCache(conn._nonces._session, account_state)
    monkeypatch.setattr(conn._nonces, "_GAP_CLEANUP_INTERVAL", 1)

    async def refuse_signature(*_args, nonce, **_kwargs):
        assert nonce == 0
        request.return_value = 2
        assert await conn.get_account_next_index(address) == 2
        request.return_value = 0
        account_state.return_value = (102, 0)
        assert await conn.reserve_nonces(address, 1) == 1
        raise ValueError("signing refused")

    conn.sign_without_nonce_tracking = AsyncMock(side_effect=refuse_signature)
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    with pytest.raises(ChainError, match="signing refused"):
        await substrate.submit(b"original", key)
    assert await conn.get_account_next_index(address) == 0
    assert await conn.get_account_next_index(address) == 3


async def test_rejected_replacement_for_consumed_nonce_does_not_create_an_owner():
    request = AsyncMock(return_value=3)
    finalized = AsyncMock(
        side_effect=lambda _address, receipts: FinalizedNonceEvidence(
            canonical=(receipts[0], 105, 0)
        )
    )
    cache = NonceCache(SimpleNamespace(request=request), finalized_inclusion=finalized)
    cache.pin("account", 2)
    replacement = cache.track_nonce_replacement("account", 2)
    assert replacement is not None
    cache.finish_nonce_replacement("account", 2, replacement, None, rejected=True)
    assert cache.receipt_tokens("account", 2) == (None, None)

    assert await cache.reserve("account", managed=True) == 3
    cache.track_mortal_submission("account", 3, 1, 110).finish()
    await cache.included(
        "account", 3, cache.token("account"), block_number=100, block_hash="0xoriginal"
    )
    request.return_value = 0
    assert [await cache.next_for("account") for _ in range(4)] == [0, 1, 2, 4]


@pytest.mark.parametrize("signing_fails", [False, True])
async def test_standalone_native_signing_preserves_its_nonce_through_reaping(
    signing_fails, monkeypatch
):
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=0)
    request = conn._nonces._session.request
    account_state = AsyncMock(return_value=(100, 2))
    conn._nonces = NonceCache(conn._nonces._session, account_state)
    monkeypatch.setattr(conn._nonces, "_GAP_CLEANUP_INTERVAL", 1)

    async def sign(*_args, nonce, **_kwargs):
        assert nonce == 0
        request.return_value = 2
        assert await conn.get_account_next_index(address) == 2
        request.return_value = 0
        account_state.return_value = (102, 0)
        assert await conn.reserve_nonces(address, 1) == 1
        if signing_fails:
            raise ValueError("signer refused")
        return SignedExtrinsic(b"standalone", "0x1", address, 0, mortal_era_deadline=128)

    conn.sign_without_nonce_tracking = AsyncMock(side_effect=sign)
    if signing_fails:
        with pytest.raises(ValueError, match="signer refused"):
            await conn.create_signed_extrinsic(b"call", key)
        assert await conn.get_account_next_index(address) == 0
    else:
        signed = await conn.create_signed_extrinsic(b"call", key)
        assert signed.nonce == 0
        assert await conn.get_account_next_index(address) == 3


async def test_unwatched_finalized_progress_recovers_from_a_later_account_reset(monkeypatch):
    request = AsyncMock(return_value=2)
    account_state = AsyncMock(return_value=(100, 2))
    cache = NonceCache(
        SimpleNamespace(request=request),
        account_state,
        finalized_height=AsyncMock(return_value=105),
    )
    monkeypatch.setattr(cache, "_GAP_CLEANUP_INTERVAL", 1)
    assert await cache.next_for("account") == 2
    cache.track_mortal_submission("account", 2, 1, 105).finish()
    request.return_value = 3
    account_state.return_value = (106, 3)
    assert await cache.next_for("account") == 3
    account_state.assert_awaited()
    assert await cache.next_for("account") == 4
    cache.track_mortal_submission("account", 4, 1, 118).finish()

    request.return_value = 0
    account_state.return_value = (110, 0)
    assert [await cache.next_for("account") for _ in range(4)] == [0, 1, 2, 5]


async def test_unwatched_reaping_releases_an_expired_nonce_below_the_next_candidate():
    conn = SubstrateConnection("ws://unused.invalid")
    request = conn._session.request = AsyncMock(return_value="0xsubmitted")
    request_nonce = AsyncMock(return_value=0)
    finalized_height = AsyncMock(return_value=104)
    conn._nonces = NonceCache(
        SimpleNamespace(request=request_nonce),
        finalized_account=AsyncMock(return_value=(105, 0)),
        finalized_height=finalized_height,
    )
    for nonce in range(3):
        assert await conn._nonces.reserve("account", managed=True) == nonce
        deadline = 105 if nonce == 2 else 112
        conn._nonces.track_mortal_submission("account", nonce, 1, deadline).finish()
        tx = SignedExtrinsic(b"test", "0x1", "account", nonce, mortal_era_deadline=deadline)
        await conn.submit_extrinsic(tx, wait_for_inclusion=False, wait_for_finalization=False)

    request.assert_awaited_with("author_submitExtrinsic", ["0x74657374"])
    # No account nonce advanced in a sample: the last transaction reaped the
    # account, which has since been funded again. A newer signer owns nonce 3.
    assert await conn._nonces.reserve("account", managed=True) == 3
    finalized_height.return_value = 105
    assert await conn.get_account_next_index("account") == 2
    finalized_height.return_value = 112
    assert [await conn.get_account_next_index("account") for _ in range(3)] == [0, 1, 4]


@pytest.mark.parametrize("deadline", [None, 110])
async def test_finalized_nonce_cleanup_keeps_live_signatures_through_reaping(deadline, monkeypatch):
    request = AsyncMock(return_value=3)
    account_nonce = AsyncMock(return_value=(104, 3))
    finalized_height = AsyncMock(return_value=104)
    finalized_state = AsyncMock(
        side_effect=lambda _address, receipts: FinalizedNonceEvidence(
            canonical=(receipts[0], 104, 0)
        )
    )
    cache = NonceCache(
        SimpleNamespace(request=request), account_nonce, finalized_height, finalized_state
    )
    monkeypatch.setattr(cache, "_GAP_CLEANUP_INTERVAL", 1)
    cache.pin("account", 2)
    cache.track_mortal_submission("account", 2, 1, deadline).finish()
    await cache.included(
        "account",
        2,
        cache.token("account"),
        finalized=True,
        block_number=100,
        block_hash="0xfinal",
    )
    assert await cache.next_for("account") == 3
    account_nonce.assert_awaited()

    request.return_value = 0
    account_nonce.return_value = (104, 0)
    assert await cache.next_for("account") == 0
    assert await cache.next_for("account") == 1
    request.return_value = 2
    if deadline is None:
        with pytest.raises(ValueError, match="nonce 2 is still reserved"):
            await cache.next_for("account")
    else:
        assert await cache.next_for("account") == 4
        finalized_height.return_value = 110
        assert await cache.next_for("account") == 2


async def test_reaped_account_reports_immortal_nonce_block_instead_of_skipping_it():
    request = AsyncMock(return_value=3)
    finalized_state = AsyncMock(
        side_effect=lambda _address, receipts: FinalizedNonceEvidence(
            canonical=(receipts[0], 105, 0)
        )
    )
    cache = NonceCache(SimpleNamespace(request=request), finalized_inclusion=finalized_state)
    cache.pin("account", 2)
    cache.track_mortal_submission("account", 2, 1, None).finish()
    await cache.included(
        "account", 2, cache.token("account"), block_number=100, block_hash="0xoriginal"
    )
    request.return_value = 0
    assert await cache.next_for("account") == 0
    assert await cache.next_for("account") == 1

    request.return_value = 2
    with pytest.raises(ValueError, match="nonce 2 is still reserved by an immortal transaction"):
        await cache.next_for("account")
    assert not await cache.pin_if_unreserved("account", 2)


async def test_nonce_evidence_reads_one_finalized_head_and_bounds_hash_checks():
    conn = SubstrateConnection("ws://unused.invalid")
    conn.get_chain_finalised_head = AsyncMock(return_value="0xfinal")
    conn.get_block_number = AsyncMock(return_value=20)
    conn._session.request = AsyncMock(return_value="0xcanonical")
    conn.query = AsyncMock()
    receipts = [NonceInclusion(n, n, f"0xfork{n}") for n in reversed(range(40))]

    evidence = await conn._finalized_inclusion_nonce("account", receipts)

    conn.get_chain_finalised_head.assert_awaited_once()
    conn.get_block_number.assert_awaited_once_with("0xfinal")
    assert [call.args[1][0] for call in conn._session.request.await_args_list] == list(
        range(20, 12, -1)
    )
    assert len(evidence.orphaned_hashes) == 8
    conn.query.assert_not_awaited()


async def test_nonce_reservations_for_other_accounts_do_not_wait_for_a_blocked_rpc():
    started = asyncio.Event()
    release = asyncio.Event()

    async def account_nonce(_method, addresses):
        if addresses == ["blocked"]:
            started.set()
            await release.wait()
        return 0

    cache = NonceCache(SimpleNamespace(request=account_nonce))
    blocked = asyncio.create_task(cache.next_for("blocked"))
    try:
        await started.wait()
        assert await asyncio.wait_for(cache.next_for("independent"), timeout=1) == 0
    finally:
        release.set()
        await blocked


async def test_unfinalized_inclusion_preserves_original_nonce_until_its_era_expires():
    request = AsyncMock(return_value=63)
    finalized_height = AsyncMock(return_value=104)
    cache = NonceCache(SimpleNamespace(request=request), finalized_height=finalized_height)
    assert await cache.next_for("account") == 63
    cache.track_mortal_submission("account", 63, 1, 105).finish()

    await cache.included("account", 63, cache.token("account"), finalized=False)
    assert await cache.next_for("account") == 64
    finalized_height.return_value = 105
    assert await cache.next_for("account") == 63


async def test_unfinalized_inclusion_preserves_a_pending_nonce_replacement():
    request = AsyncMock(return_value=63)
    cache = NonceCache(
        SimpleNamespace(request=request), finalized_height=AsyncMock(return_value=105)
    )
    assert await cache.next_for("account") == 63
    cache.track_mortal_submission("account", 63, 1, 105).finish()
    replacement = cache.track_nonce_replacement("account", 63)
    assert replacement is not None

    await cache.included("account", 63, cache.token("account"), finalized=False)
    assert await cache.next_for("account") == 64
    cache.finish_nonce_replacement("account", 63, replacement, None, rejected=True)
    assert await cache.next_for("account") == 63


async def test_explicit_replacement_holds_nonce_while_awaiting_signature():
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=63)
    conn._nonces = NonceCache(conn._nonces._session, finalized_height=AsyncMock(return_value=105))
    assert await conn.get_account_next_index(address) == 63
    conn.track_mortal_nonces(address, 63, 1, 105).finish()

    async def refuse_signature(*_args, **_kwargs):
        assert await conn.get_account_next_index(address) == 64
        raise ValueError("signing refused")

    conn.sign_without_nonce_tracking = AsyncMock(side_effect=refuse_signature)
    conn.submit_extrinsic = AsyncMock()
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    with pytest.raises(ChainError, match="signing refused"):
        await substrate.submit(b"replacement", key, nonce=63)
    conn.submit_extrinsic.assert_not_awaited()
    assert await conn.get_account_next_index(address) == 63


async def test_multisig_nonce_recovers_after_its_mortal_approval_expires():
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=63)
    finalized_height = AsyncMock(return_value=227)
    conn._nonces = NonceCache(conn._nonces._session, finalized_height=finalized_height)
    conn.create_multisig_extrinsic = AsyncMock(
        return_value=SignedExtrinsic(b"approval", "0x1", address, 63, mortal_era_deadline=228)
    )
    conn.submit_extrinsic = AsyncMock(side_effect=SubstrateRequestException("connection lost"))
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    result = await substrate.submit_multisig(b"call", key, object())
    assert result.data["submission_outcome_unknown"]
    assert conn.create_multisig_extrinsic.call_args.kwargs == {
        "nonce": 63,
        "era": {"period": 128},
        "nonce_reserved": True,
    }
    assert await conn.get_account_next_index(address) == 64
    finalized_height.return_value = 228
    assert await conn.get_account_next_index(address) == 63
    assert await conn.get_account_next_index(address) == 65


async def test_unwatched_classical_submission_recovers_only_after_its_era_expires():
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=63)
    observed = conn._nonces._session.request
    finalized_height = AsyncMock(return_value=104)
    conn._nonces = NonceCache(conn._nonces._session, finalized_height=finalized_height)
    conn.sign_without_nonce_tracking = AsyncMock(
        return_value=SignedExtrinsic(b"envelope", "0x1", address, 63, mortal_era_deadline=105)
    )
    conn.submit_extrinsic = AsyncMock()
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn

    result = await substrate.submit(
        b"call", key, wait_for_inclusion=False, wait_for_finalization=False
    )
    assert result.success
    observed.return_value = 64
    assert await substrate.reserve_nonce_pair(address) == 64

    observed.return_value = 63
    assert await conn.get_account_next_index(address) == 66
    finalized_height.return_value = 105
    assert await conn.get_account_next_index(address) == 63
    assert await conn.get_account_next_index(address) == 67


@pytest.mark.parametrize("consumed", [0, 1, 2])
@pytest.mark.parametrize("disconnect", [False, True])
async def test_shield_pair_recovers_only_unused_nonces_after_finalized_expiry(consumed, disconnect):
    key = Keypair.create_from_uri("//Alice")
    address = key.ss58_address
    conn, _ = connection(key, pending=63)
    finalized_height = AsyncMock(return_value=104)
    finalized_nonce = AsyncMock(return_value=(104, 63))
    conn._nonces = NonceCache(conn._nonces._session, finalized_nonce, finalized_height)
    conn.sign_without_nonce_tracking = AsyncMock(
        return_value=SignedExtrinsic(b"carrier", "0x1", address, 63, mortal_era_deadline=105)
    )
    conn.submit_extrinsic = AsyncMock(
        side_effect=SubstrateRequestException("connection lost") if disconnect else None
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    assert await substrate.reserve_nonce_pair(address) == 63
    result = await substrate.submit(
        b"carrier",
        key,
        nonce=63,
        shield_nonce_reserved=True,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert result.success is not disconnect
    assert await conn.get_account_next_index(address) == 65

    finalized_height.return_value = 105
    finalized_nonce.return_value = (105, 63 + consumed)
    assert await conn.get_account_next_index(address) == (66 if consumed == 2 else 63 + consumed)


@pytest.mark.parametrize("failure", ["rpc", "disconnect"])
@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_nonce_lookup_failure_preserves_existing_shield_reservations(crypto_type, failure):
    key = mock_key(crypto_type)
    conn, _ = connection(key, pending=63)
    await conn.prepare_hashed_snapshot(key, reserve_nonces=True)
    conn.create_signed_extrinsic = AsyncMock()
    conn._nonces._session.request.side_effect = (
        SubstrateRequestException("nonce lookup refused")
        if failure == "rpc"
        else OSError("connection lost")
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    if failure == "rpc":
        assert not (await substrate.submit(b"call", key)).success
    else:
        with pytest.raises(ChainError):
            await substrate.submit(b"call", key)
    conn.create_signed_extrinsic.assert_not_called()
    conn._nonces._session.request.side_effect = None
    assert await asyncio.gather(
        conn._nonces.next_for(key.ss58_address), conn._nonces.next_for(key.ss58_address)
    ) == [65, 66]


@pytest.mark.parametrize("method", ["submit_signed", "submit_signature"])
@pytest.mark.parametrize("failure", ["pool", "disconnect"])
async def test_external_fixed_submit_failure_preserves_unrelated_reservations(
    native_key, method, failure
):
    conn, _ = connection(native_key, pending=63)
    snapshot = await conn.prepare_hashed_snapshot(native_key, reserve_nonces=True)
    assert await conn._nonces.next_for(native_key.ss58_address) == 65
    conn.submit_extrinsic = AsyncMock(
        side_effect=(
            ExtrinsicSubmissionRejected("Invalid Transaction")
            if failure == "pool"
            else OSError("connection lost")
        )
    )
    substrate = RpcSubstrate("ws://unused.invalid")
    substrate._substrate = conn
    if method == "submit_signed":
        args = (object(), native_key)
    else:
        codec = OfflineCodec()
        codec.constant = lambda *_: bytes([4, 5])
        prepared = prepare_mldsa_extrinsic(
            codec,
            b"external call",
            replace(snapshot, nonce=66),
            era="00",
            genesis_hash=GENESIS,
            era_block_hash=GENESIS,
        )
        conn.attach_signature = AsyncMock(return_value=object())
        args = (prepared, bytes(5367))
    if failure == "pool":
        assert not (await getattr(substrate, method)(*args)).success
    else:
        with pytest.raises(ChainError):
            await getattr(substrate, method)(*args)
    # Neither the hidden inner nonce nor another locally reserved transaction
    # belongs to this externally supplied extrinsic's failure cleanup.
    assert await conn._nonces.next_for(native_key.ss58_address) == 66


@pytest.mark.parametrize(
    "failure", ["sign", "oversize", "compose", "carrier", "expired", "inner", "pending"]
)
@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_shield_abandoned_nonces_recover_without_reusing_concurrent_reservation(
    crypto_type, monkeypatch, failure
):
    key = mock_key(crypto_type)
    conn, _ = connection(key, pending=63)

    async def sign(*_args, **_kwargs):
        # A second caller reserves its own transaction while Shield is preparing.
        assert await conn._nonces.next_for(key.ss58_address) == 65
        if failure == "sign":
            raise ValueError("signing aborted")
        return b"inner", "0xinner"

    substrate = SimpleNamespace(
        mev_next_key=AsyncMock(return_value=(bytes(1184), 3)),
        block_number=AsyncMock(return_value=0),
        block_hash=AsyncMock(return_value=GENESIS),
        prepare_hashed_snapshot=conn.prepare_hashed_snapshot,
        release_nonce_reservation=conn.release_nonce_reservation,
        sign_extrinsic=sign,
        compose=AsyncMock(return_value=b"outer"),
        submit=AsyncMock(
            return_value=ExtrinsicResult(
                success=failure != "carrier", message="carrier", block_hash="0xincluded"
            )
        ),
    )
    if failure == "compose":
        substrate.compose.side_effect = ValueError("composition aborted")
    monkeypatch.setattr(
        "bittensor.executor._core.encrypt_mlkem768",
        lambda *_args, **_kwargs: bytes(32769) if failure == "oversize" else b"ciphertext",
    )
    executor = Executor(substrate)
    executor._resolve_shielded_inner = AsyncMock(
        return_value=ExtrinsicResult(
            success=False,
            message="inner failed or expired",
            error=ChainError(
                "inner failed or expired",
                "ShieldInnerExpired" if failure == "expired" else "CallFailed",
            ),
        )
    )
    options = dict(
        period=8,
        wait_for_inclusion=failure != "pending",
        wait_for_finalization=failure == "carrier",
    )
    if failure in ("sign", "oversize", "compose"):
        with pytest.raises(ValueError):
            await executor._submit_encrypted_call(b"call", key, {}, **options)
        substrate.submit.assert_not_called()
        expected = 63
    else:
        result = await executor._submit_encrypted_call(b"call", key, {}, **options)
        assert result.success == (failure == "pending")
        # A failed (or landed-but-failed) carrier still follows the inner: n+1
        # stays reserved unless the follow-up proves ShieldInnerExpired.
        # A failed inner also consumed n+1; only an expired/missing inner frees it.
        kept = failure in ("inner", "pending", "carrier")
        conn._nonces._session.request.return_value = 65 if kept else 64
        expected = 66 if kept else 64
    assert await conn._nonces.next_for(key.ss58_address) == expected
    # Neither release nor RPC reconciliation can reclaim the other caller's 65.
    assert await conn._nonces.next_for(key.ss58_address) != 65


@pytest.mark.parametrize("outcome", ["expired", "unfinalized", "unavailable"])
async def test_shield_expiration_requires_observed_finalized_era_end(outcome):
    from tests.harness.fake_substrate import success_result

    substrate = SimpleNamespace(
        block_hash=AsyncMock(
            side_effect=lambda block: None if outcome == "unavailable" else f"0x{block:064x}"
        ),
        block_time=AsyncMock(return_value=0),
        find_extrinsic=AsyncMock(return_value=None),
        finalized_block_number=AsyncMock(return_value=11 if outcome == "expired" else 10),
    )
    executor = Executor(substrate)
    if outcome == "expired":
        result = await executor._resolve_shielded_inner(success_result(10), "0xinner", 11)
        assert not result.success and result.error.name == "ShieldInnerExpired"
    else:
        with pytest.raises(ChainError, match=r"expir|finaliz"):
            await executor._resolve_shielded_inner(success_result(10), "0xinner", 11)


@pytest.mark.parametrize("crypto_type", [8, 9, 11])
async def test_fee_dummy_has_full_proof_and_never_unlocks_or_reads_registry(
    crypto_type,
):
    key = mock_key(crypto_type)
    conn, codec = connection(key)
    await conn.sign_without_nonce_tracking(b"call", key, nonce=64, signature=bytes(64))
    assert codec.nonce == 64
    assert len(codec.proof) == hashed_proof_length(crypto_type)
    assert codec.proof[32:42] == bytes((2, PQ_PROFILES[crypto_type])) + bytes(8)
    public_length, signature_length = pq_lengths(crypto_type)
    assert codec.proof[42 : 42 + public_length] == bytes(public_length)
    assert codec.proof[106 + public_length :] == bytes(signature_length)
    key.at_generation.assert_not_called()
    key.sign_hashed.assert_not_called()


@pytest.mark.parametrize("crypto_type", [8, 9, 11])
def test_standard_ms_has_one_address_and_no_registration_lookup(
    crypto_type,
):
    key = mock_key(crypto_type)
    assert is_stateless_pq(key) and not requires_registration(key)
    assert receiving_address(key) == key.ss58_address
    fields = address_fields(key, network="finney")
    assert fields == {"ss58": key.ss58_address}
    check_registration(SimpleNamespace(), [fields])
    rotating = SimpleNamespace(crypto_type=7)
    assert requires_registration(rotating)


@pytest.fixture
def native_key():
    key = Keypair.create_from_seed(bytes([23]) * 32, 8)
    assert bytes(key.hashed_descriptor)[:2] == b"\x02\x05", "rebuild bittensor-core for fixed MS"
    return key


def test_native_seed_restore_and_watch_only_keep_standard_identity(native_key, tmp_path):
    wallet = Wallet("standard", path=str(tmp_path))
    wallet.regenerate_coldkey(
        seed=bytes([23]) * 32, crypto_type=8, use_password=False, suppress=True
    )
    assert wallet.coldkeypub.ss58_address == native_key.ss58_address
    assert receiving_address(wallet.coldkeypub) == native_key.ss58_address
    watch = Wallet("watch", path=str(tmp_path))
    watch.regenerate_coldkeypub(ss58_address=native_key.ss58_address, crypto_type=8)
    assert watch.coldkeypub.ss58_address == native_key.ss58_address
    assert not requires_registration(watch.coldkeypub)


async def test_native_local_recipient_does_not_add_setup_or_deposit(native_key, tmp_path):
    recipient = Wallet("recipient", path=str(tmp_path))
    recipient.regenerate_coldkey(
        seed=bytes([23]) * 32, crypto_type=8, use_password=False, suppress=True
    )
    chain = SimpleNamespace(query=AsyncMock(side_effect=AssertionError("no registry lookup")))
    intent = Transfer(dest_ss58=native_key.ss58_address, amount_tao=1)
    call = object()
    result, extras = await with_recipient_registration(chain, recipient, intent, call)
    assert result is call and extras == {}
    chain.query.assert_not_called()


def test_native_offline_proof_uses_nonce_but_no_generation(native_key):
    descriptor = bytes(native_key.hashed_descriptor)
    authority = HashedSigningSnapshot(
        "0xfinalized", native_key.ss58_address, 8, descriptor, 0, descriptor[2:], 64
    )
    codec = OfflineCodec()
    codec.constant = lambda *_: bytes([4, 5])
    prepared = prepare_mldsa_extrinsic(
        codec, b"call", authority, era="00", genesis_hash=GENESIS, era_block_hash=GENESIS
    )
    proof = sign_prepared_mldsa(prepared, native_key, codec=codec, expected_genesis_hash=GENESIS)
    assert len(proof) == 5367 and proof[34:42] == bytes(8)
    with pytest.raises(ValueError, match="invalid versioned"):
        replace(prepared, authority=replace(authority, generation=1)).validate()
    with pytest.raises(ValueError, match="invalid versioned"):
        replace(
            prepared,
            unsigned=replace(prepared.unsigned, nonce=2**32 - 1),
            authority=replace(authority, nonce=2**32 - 1),
        ).validate()


@pytest.mark.parametrize("nonce", [63, 16383, 2**30 - 1])
@pytest.mark.parametrize("carrier_size", [8192, 8193, 32768, 32769])
async def test_stateless_shield_quote_matches_native_proof_and_ciphertext_at_nonce_boundaries(
    native_key, nonce, carrier_size
):
    class CompactNonceCodec(Codec):
        def encode_signed_extrinsic(self, call, **kwargs):
            body, _ = super().encode_signed_extrinsic(call, **kwargs)
            body += golden_codec().encode_compact(kwargs["nonce"])
            body = golden_codec().encode_compact(len(body)) + body
            return body, "0x" + blake2b(body, digest_size=32).hexdigest()

    conn, _ = connection(native_key, pending=nonce)
    codec = CompactNonceCodec()
    conn._runtimes.codec_at.return_value = codec
    era = {"period": 8, "current": 100}
    conn._normalize_era_at = AsyncMock(return_value=(era, GENESIS))
    conn.compose_call = AsyncMock(return_value=b"carrier")
    conn.get_payment_info = AsyncMock(return_value={"partial_fee": 17})
    size = carrier_size - SHIELD_ENCRYPTION_OVERHEAD - 5367 - 8
    for _ in range(4):
        call = bytes([42]) * size
        actual = await conn.sign_without_nonce_tracking(call, native_key, nonce=nonce + 1, era=era)
        delta = carrier_size - SHIELD_ENCRYPTION_OVERHEAD - len(actual.data)
        if not delta:
            break
        size += delta
    encrypted = bittensor_core.encrypt_mlkem768(bytes(1184), actual.data, include_key_hash=True)
    assert len(encrypted) == carrier_size
    public = native_key.public_only()
    if carrier_size > 32768:
        with pytest.raises(ValueError, match="32768-byte carrier limit"):
            await conn.get_shielded_payment_info(call, public, period=8)
        conn.compose_call.assert_not_called()
    else:
        await conn.get_shielded_payment_info(call, public, period=8)
        assert codec.nonce == nonce + 1
        assert len(conn.compose_call.call_args.args[2]["ciphertext"]) == len(encrypted)
        assert conn.compose_call.call_args.kwargs == {"block_hash": "0xfinalized"}
        assert conn.get_payment_info.call_args.kwargs == {
            "nonce": nonce,
            "era": era,
            "_block_hash": "0xfinalized",
        }
    assert conn._nonces._nonces == {}


async def test_fixed_client_plan_preserves_signing_scheme_and_enforces_large_carrier_fee(
    native_key, monkeypatch
):
    from bittensor import Balance, Client, Policy
    from bittensor.intents import Batch
    from bittensor.result import PolicyError
    from tests.harness.samples import BOB
    from tests.unit.test_submission_costs import chain

    substrate = chain()
    wire = golden_codec()

    async def compose(call):
        return call if hasattr(call, "data") else wire.compose_call(*call)

    substrate.compose = compose
    substrate.decode_scale = AsyncMock(side_effect=wire.decode)
    child = wire.compose_call("Balances", "transfer_keep_alive", {"dest": BOB, "value": 10**9})
    for count in range(1, 100):
        call = wire.compose_call("Utility", "batch_all", {"calls": [child] * count})
        if len(wire.call_data(call)) + 5367 + SHIELD_ENCRYPTION_OVERHEAD > 8192:
            break
    carrier_sizes = []

    async def carrier_fee(call, public, *, period):
        assert public.crypto_type == 8
        conn, _ = connection(public)
        conn._normalize_era_at = AsyncMock(
            return_value=({"period": period, "current": 100}, GENESIS)
        )
        conn.compose_call = AsyncMock(
            side_effect=lambda _module, _function, params, **_kwargs: params["ciphertext"]
        )

        async def quote(outer, *_args, **_kwargs):
            carrier_sizes.append(len(outer))
            return {"partial_fee": 700 if len(outer) > 8192 else 70}

        conn.get_payment_info = quote
        info = await conn.get_shielded_payment_info(wire.call_data(call), public, period=period)
        return Balance.from_rao(info["partial_fee"])

    substrate.estimate_shielded_carrier_fee = carrier_fee
    client = Client("local", substrate=substrate)
    intent = Batch([Transfer(BOB, 1) for _ in range(count)])
    policy = Policy(max_fee_tao=Balance.from_rao(170))
    plan = await client.plan(intent, native_key, shielded=True, policy=policy)
    assert carrier_sizes and all(8192 < size < 8250 for size in carrier_sizes)
    assert plan.fee.rao == 800 and not plan.ok
    unlock = Mock(side_effect=AssertionError("fee cap must reject before private signing"))
    monkeypatch.setattr("bittensor.executor.resolve_signer", unlock)
    with pytest.raises(PolicyError, match="max_fee_tao"):
        await client.execute(intent, native_key, shielded=True, policy=policy)
    unlock.assert_not_called()


@pytest.mark.parametrize("route", ["client", "multisig", "cli"])
async def test_carrier_quote_entry_points_retain_fixed_public_key(native_key, route):
    from bittensor import Client
    from bittensor.cli.context import AppContext
    from bittensor.cli.output import Output
    from bittensor.multisig import check_multisig_funds
    from tests.harness.samples import BOB
    from tests.unit.test_submission_costs import chain

    substrate = chain()
    substrate.query = AsyncMock(wraps=substrate.query)
    client = Client("local", substrate=substrate)
    public = native_key.public_only()
    call = ("System", "remark", {"remark": b"fee quote"})
    if route == "client":
        await client.estimate_shielded_carrier_fee(public, call)
    elif route == "multisig":
        await check_multisig_funds(
            substrate,
            signer_ss58=public.ss58_address,
            threshold=2,
            opening=False,
            outer_call=call,
            fee_keypair=public,
            shielded=True,
        )
    else:
        context = AppContext(
            "local", "unused", "default", "/tmp", True, False, Output(json_mode=True)
        )
        assert (
            await context._shield_outer_fee_shortfall(
                client,
                public.ss58_address,
                call=call,
                intent=Transfer(BOB, 1),
                wallet=native_key,
                account_registration=False,
            )
            is None
        )
    assert substrate.estimate_shielded_carrier_fee.await_args.args[1].crypto_type == 8
    assert not any(
        call.args[:2] == ("HashedAccounts", "MlDsaAccounts")
        for call in substrate.query.call_args_list
    )
