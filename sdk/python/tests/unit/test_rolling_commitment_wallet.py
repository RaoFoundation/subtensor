import hashlib
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import bittensor_core

from bittensor import pq_migration as pq
from bittensor import wallets
from bittensor._transport import extrinsics as ex
from bittensor.sp_core import ss58_encode


def unsigned(crypto_type, address=bytes([9]) * 32):
    call = bytes(range(200)) * 2
    parts = (call, bytes([1]) * 16, bytes([2]) * 32)
    codec = SimpleNamespace(spec_version=1, transaction_version=1, extrinsic_version=4)
    codec.signature_payload_parts = lambda *args, **kwargs: parts
    codec.call_data = lambda value: value
    codec.signed_extension_identifiers = lambda: []
    result = ex.prepare_extrinsic(
        codec,
        call,
        crypto_type=crypto_type,
        address=ss58_encode(address),
        public_key=address,
        era="00",
        nonce=0,
        genesis_hash="0x" + "08" * 32,
        era_block_hash="0x" + "08" * 32,
        _pq_migration=True,
    )
    assert result.payload == b"bittensor/pq-keys/account-tx/v2" + address + b"".join(parts)
    return codec, result, address


def test_rolling_signature_preserves_fixed_fields(monkeypatch):
    codec, request, address = unsigned(4)
    signature = bytes([2]) * 49 + bytes([3]) * 96 + bytes([4]) * 32
    encoded = Mock(return_value=(b"signed", b"hash"))
    monkeypatch.setattr(codec, "encode_pq_commitment_extrinsic", encoded, raising=False)
    monkeypatch.setattr(ex, "_normalize_signature", lambda value, version: (value, version))
    ex.attach_signature(codec, request, signature)
    assert encoded.call_args.kwargs["signature"] == signature
    assert encoded.call_args.kwargs["signature_version"] == 4
    assert encoded.call_args.kwargs["public_key"] == address


def test_serialized_commitment_request_preserves_account_bound_routing(monkeypatch):
    codec, request, account = unsigned(4)
    imported = ex.UnsignedExtrinsic.from_dict(request.to_dict())
    assert imported == request
    assert imported._pq_migration
    signature = bytes([2]) * 49 + bytes([3]) * 96 + bytes([4]) * 32
    encoded = Mock(return_value=(b"signed", b"hash"))
    monkeypatch.setattr(codec, "encode_pq_commitment_extrinsic", encoded, raising=False)
    ex.attach_signature(codec, imported, signature)
    assert encoded.call_args.kwargs["signature"] == signature
    assert encoded.call_args.kwargs["public_key"] == account
    tampered = {**request.to_dict(), "public_key": bytes([99]) * 32}
    assert not ex.UnsignedExtrinsic.from_dict(tampered)._pq_migration


def test_reveal_signature_retains_bounded_vector_prefixes(monkeypatch):
    codec, request, address = unsigned(5)
    # signer | compact(1952) | public | compact(3309) | signature
    signature = address + b"\x81\x1e" + b"\x07" * 1952 + b"\xb5\x33" + b"\x08" * 3309
    encoded = Mock(return_value=(b"signed", b"hash"))
    monkeypatch.setattr(codec, "encode_pq_commitment_extrinsic", encoded, raising=False)
    monkeypatch.setattr(ex, "_normalize_signature", lambda value, version: (value, version))
    ex.attach_signature(codec, request, signature)
    assert encoded.call_args.kwargs["signature"] == signature
    assert encoded.call_args.kwargs["signature_version"] == 5
    assert len(signature) == 32 + 1953 + 3312


def test_same_wallet_save_failure_restores_existing_files(tmp_path, monkeypatch):
    wallet = wallets.Wallet(name="source", path=str(tmp_path))
    source = wallets.Keypair.create_from_seed(bytes([7]) * 32)
    wallet._set_coldkeypub(source, overwrite=False)
    key = bittensor_core.PqMigrationKeypair.from_pq_seed(bytes([8]) * 32)
    public_before = bytes(Path(wallet.coldkeypub_file.path).read_bytes())
    secret_before = b"existing PQ secret"
    Path(wallet.coldkey_file.path).write_bytes(secret_before)

    def fail_save(*args):
        raise OSError("simulated write failure")

    monkeypatch.setattr(bittensor_core.PqMigrationKeypair, "save", fail_save)
    try:
        pq.save_wallet(key, wallet, wallet, "test-password", pq_key_type="p384-rolling")
    except OSError as error:
        assert str(error) == "simulated write failure"
    else:
        raise AssertionError("the simulated failure must propagate")
    assert Path(wallet.coldkeypub_file.path).read_bytes() == public_before
    assert Path(wallet.coldkey_file.path).read_bytes() == secret_before


def rolling_wallet(tmp_path):
    import json

    wallet = wallets.Wallet(name="source", path=str(tmp_path))
    source = wallets.Keypair.create_from_seed(bytes([7]) * 32)
    wallet._set_coldkeypub(source, overwrite=False)
    key = bittensor_core.PqMigrationKeypair.from_pq_seed(bytes([8]) * 32)
    pq.save_wallet(key, wallet, wallet, "test-password", pq_key_type="p384-rolling")
    pub_meta = json.loads(Path(wallet.coldkeypub_file.path).read_text())
    assert "pqPublicKey" not in pub_meta
    assert pub_meta["pqInitialCommitment"] == (
        "0x" + bytes(key.p384_rolling_keypair(0).commitment).hex()
    )
    assert pq.local_binding(wallet) == (True, True, None)
    signer = pq.PqMigrationSigner(wallet, password="test-password")
    assert not hasattr(signer, "_rolling_seed")
    assert signer.is_p384_rolling
    assert signer.crypto_type == 4
    assert (
        signer.pq_public_key
        == bittensor_core.P384RollingKeypair.from_pq_seed(bytes([8]) * 32, 0).public_key
    )
    return signer, key


def test_rolling_wallet_recovers_and_rotates_deterministically(tmp_path, monkeypatch):
    signer, key = rolling_wallet(tmp_path)
    next_key = bittensor_core.P384RollingKeypair.from_pq_seed(bytes([8]) * 32, 1)
    commitment = {
        "alg": "P384Rolling",
        "hash": "0x" + bytes(next_key.commitment).hex(),
    }

    class Substrate:
        async def query(self, pallet, storage, args):
            assert (pallet, storage, args) == ("PqKeys", "PqCommitmentOf", [signer.ss58_address])
            return commitment

    monkeypatch.setattr(
        pq,
        "unlock_pq_signer",
        lambda *args, **kwargs: key.signer(pq.ss58_decode(signer.ss58_address)),
    )

    async def verify():
        await pq.verify_binding(Substrate(), signer)
        assert signer.cached_index == 1
        signature = signer.sign(b"full payload")
        assert len(signature) == 49 + 96 + 32
        following = bittensor_core.P384RollingKeypair.from_pq_seed(bytes([8]) * 32, 2)
        assert signature[49 + 96 :] == bytes(following.commitment)
        assert signer.cached_index == 2
        assert not hasattr(signer, "_rolling_seed")

    import asyncio

    asyncio.run(verify())


def test_rolling_windowed_recovery_scales_beyond_1024_and_handles_reorg():
    pq_seed = bytes([8]) * 32
    key = bittensor_core.PqMigrationKeypair.from_pq_seed(pq_seed)
    high = key.p384_rolling_keypair(1030)
    recovered = pq.recover_rolling_keypair(key, bytes(high.commitment), start_hint=1028)
    assert recovered.index == 1030
    # Reorg below start_hint falls back cleanly.
    reorged = key.p384_rolling_keypair(1020)
    recovered_reorg = pq.recover_rolling_keypair(key, bytes(reorged.commitment), start_hint=1030)
    assert recovered_reorg.index == 1020
    # Direct raw pq_seed recovery also works via recover_from.
    recovered_seed = pq.recover_rolling_keypair(pq_seed, bytes(high.commitment), start_hint=0)
    assert recovered_seed.index == 1030


def test_committed_ml_dsa_switches_to_reveal(monkeypatch):
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([5]) * 32)
    commitment = hashlib.blake2b(
        b"bittensor/pq-keys/commitment/v1\x01" + bytes(key.public_key), digest_size=32
    ).hexdigest()
    wallet = SimpleNamespace(coldkeypub=SimpleNamespace(ss58_address=ss58_encode(bytes([9]) * 32)))
    monkeypatch.setattr(pq, "wallet_scheme", lambda _wallet: "ml-dsa-65")
    signer = pq.PqMigrationSigner(wallet, password="test-password")
    monkeypatch.setattr(
        pq,
        "unlock_pq_signer",
        lambda *args, **kwargs: key.signer(bytes([9]) * 32),
    )

    class Substrate:
        async def query(self, pallet, storage, args):
            return {"alg": "MlDsa65", "hash": commitment} if storage == "PqCommitmentOf" else None

    import asyncio

    asyncio.run(pq.verify_binding(Substrate(), signer))
    assert signer.is_pq_commitment_reveal
    assert signer.crypto_type == 5
    signature = signer.sign(b"payload")
    assert len(signature) == 32 + 1953 + 3312
    assert signature[:32] == bytes([9]) * 32
    assert signature[32:34] == b"\x81\x1e"
    assert signature[-3311:-3309] == b"\xb5\x33"


async def test_generic_transport_refreshes_commitment_authority(monkeypatch):
    from bittensor._transport import interface

    signer = SimpleNamespace(crypto_type=3, is_pq_migration=True)
    connection = interface.SubstrateConnection.__new__(interface.SubstrateConnection)
    calls = []
    verify = AsyncMock(side_effect=lambda client, key: calls.append((client, key)))
    monkeypatch.setattr(pq, "verify_binding", verify)
    signed = SimpleNamespace(data=b"extrinsic")

    async def assemble(*args, **kwargs):
        return signed

    monkeypatch.setattr(interface, "_sign_and_assemble", assemble)
    connection._runtimes = SimpleNamespace(codec_at=lambda _: _async_value(Mock(spec_version=1)))
    connection._normalize_era = lambda _: _async_value(("00", "0x08"))
    connection.genesis_hash = lambda: _async_value("0x08")
    assert await connection.sign_without_nonce_tracking(b"call", signer, nonce=0) is signed
    assert calls == [(connection, signer)]
    assert (
        await connection.sign_without_nonce_tracking(b"quote", signer, nonce=0, signature=bytes(64))
        is signed
    )
    assert len(calls) == 1


async def _async_none():
    return None


async def _async_value(value):
    return value


def test_rolling_transition_variant_7_sign_attach_fee_and_mev_shield(tmp_path, monkeypatch):
    import asyncio

    import pytest

    from bittensor._transport import interface

    signer, key = rolling_wallet(tmp_path)
    monkeypatch.setattr(
        pq,
        "unlock_pq_signer",
        lambda *args, **kwargs: key.signer(pq.ss58_decode(signer.ss58_address)),
    )
    transition = signer.transition_to_mldsa65()
    assert transition.crypto_type == 7
    assert transition.is_p384_rolling is True
    assert transition.is_p384_transition is True
    assert transition.next_alg == 1
    assert transition.next_hash == bytes.fromhex(pq.commitment(bytes(key.public_key), "MlDsa65"))

    # verify_binding recovers the active rolling index while preserving variant 7.
    active = key.p384_rolling_keypair(2)

    class Substrate:
        async def query(self, pallet, storage, args):
            return {"alg": "P384Rolling", "hash": "0x" + bytes(active.commitment).hex()}

    asyncio.run(pq.verify_binding(Substrate(), transition))
    assert transition.cached_index == 2
    assert transition.crypto_type == 7

    # Variant 7 keeps full >256-byte payloads and attach_signature validates 178 bytes.
    _, wrong_request, _ = unsigned(7)
    with pytest.raises(ValueError, match="different account"):
        transition.sign_unsigned_extrinsic(wrong_request)
    assert transition.cached_index == 2
    codec, request, address = unsigned(7, transition.public_key)
    sig = transition.sign_unsigned_extrinsic(request)
    assert len(sig) == 49 + 96 + 1 + 32
    assert sig[:49] == bytes(active.public_key)
    assert sig[49 + 96] == 1
    assert sig[49 + 96 + 1 :] == transition.next_hash
    assert transition.cached_index == 3
    assert signer.cached_index == 3

    encoded = Mock(return_value=(b"signed", b"hash"))
    monkeypatch.setattr(codec, "encode_pq_commitment_extrinsic", encoded, raising=False)
    ex.attach_signature(codec, request, sig)
    assert encoded.call_args.kwargs["signature"] == sig
    assert encoded.call_args.kwargs["signature_version"] == 7
    assert encoded.call_args.kwargs["public_key"] == address

    # Wrong length is rejected.
    with pytest.raises(ValueError, match="transition signature"):
        ex.attach_signature(codec, request, sig[:-1])

    # Fee placeholder matches variant 7 wire length (178 bytes) and MEV Shield splits into
    # v4 outer (index i) + v7 inner transition (index i + 1).
    placeholder = interface._fee_placeholder_signature(transition)
    assert len(placeholder) == 178
    asyncio.run(
        ex.create_signed_extrinsic(
            codec,
            b"call",
            transition,
            era="00",
            nonce=0,
            genesis_hash="0x" + "08" * 32,
            era_block_hash="0x" + "08" * 32,
            signature=placeholder,
        )
    )
    assert encoded.call_args.kwargs["signature_version"] == 7
    inner_shield, outer_shield = asyncio.run(
        pq.prepare_shielded_pq_signers(Substrate(), transition)
    )
    assert outer_shield.crypto_type == 4
    assert inner_shield.crypto_type == 7
    outer_sig = outer_shield.sign(b"outer")
    inner_sig = inner_shield.sign(b"inner")
    assert len(outer_sig) == 49 + 96 + 32
    assert outer_sig[:49] == bytes(active.public_key)
    assert len(inner_sig) == 49 + 96 + 1 + 32
    assert inner_sig[:49] == bytes(key.p384_rolling_keypair(3).public_key)
    assert inner_sig[49 + 96] == 1
    assert inner_sig[49 + 96 + 1 :] == transition.next_hash


# Reopening a same-seed p384-rolling wallet after a #52 P-384 -> ML-DSA-65 transition must
# keep verifying and signing with the transitioned MlDsa65 commitment/key instead of bricking.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_reopened_rolling_wallet_signs_after_same_seed_mldsa65_transition(tmp_path):
    import asyncio

    import pytest

    signer, key = rolling_wallet(tmp_path)
    wallet = signer._wallet
    mldsa_pub = bytes(key.public_key)
    mldsa_commit = {"alg": "MlDsa65", "hash": "0x" + pq.commitment(mldsa_pub, "MlDsa65")}

    # 1. Reopened wallet (coldkeypub.txt still says p384-rolling) with on-chain MlDsa65 commitment.
    reopened_unrevealed = pq.PqMigrationSigner(wallet, password="test-password")
    assert reopened_unrevealed.scheme == "p384-rolling"
    assert reopened_unrevealed.is_p384_rolling is True
    assert reopened_unrevealed.crypto_type == 4

    class TransitionedCommittedSubstrate:
        async def query(self, pallet, storage, args, block_hash=None):
            return mldsa_commit if storage == "PqCommitmentOf" else None

    asyncio.run(pq.verify_binding(TransitionedCommittedSubstrate(), reopened_unrevealed))
    assert reopened_unrevealed.scheme == "ml-dsa-65"
    assert reopened_unrevealed.is_p384_rolling is False
    assert reopened_unrevealed.is_pq_commitment_reveal is True
    assert reopened_unrevealed.crypto_type == 5
    reveal_sig = reopened_unrevealed.sign(b"post-transition reveal")
    assert len(reveal_sig) == 32 + 1953 + 3312

    # Shielded signer preparation also adapts for transitioned rolling wallets.
    reopened_for_shield = pq.PqMigrationSigner(wallet, password="test-password")
    inner, outer = asyncio.run(
        pq.prepare_shielded_pq_signers(TransitionedCommittedSubstrate(), reopened_for_shield)
    )
    assert inner.crypto_type == 3
    assert outer.crypto_type == 5

    # 2. Reopened wallet after ML-DSA-65 reveal (PqKeyOf present, PqCommitmentOf None).
    reopened_revealed = pq.PqMigrationSigner(wallet, password="test-password")

    class TransitionedRevealedSubstrate:
        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "PqKeyOf":
                return {"scheme": "MlDsa65", "public": mldsa_pub}
            return None

    asyncio.run(pq.verify_binding(TransitionedRevealedSubstrate(), reopened_revealed))
    assert reopened_revealed.scheme == "ml-dsa-65"
    assert reopened_revealed.is_p384_rolling is False
    assert reopened_revealed.is_pq_commitment_reveal is False
    assert reopened_revealed.crypto_type == 3
    std_sig = reopened_revealed.sign(b"post-reveal tx")
    assert len(std_sig) == 32 + 3309

    # 3. Mismatched MlDsa65 commitment is still rejected.
    reopened_bad = pq.PqMigrationSigner(wallet, password="test-password")

    class WrongMldsaSubstrate:
        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "PqCommitmentOf":
                return {"alg": "MlDsa65", "hash": "0x" + "99" * 32}
            return None

    with pytest.raises(ValueError, match="does not match"):
        asyncio.run(pq.verify_binding(WrongMldsaSubstrate(), reopened_bad))

    # 4. P384TransitionSigner still refuses an already-transitioned MlDsa65 account.
    transition = pq.PqMigrationSigner(wallet, password="test-password").transition_to_mldsa65()
    with pytest.raises(ValueError, match="not P384Rolling"):
        asyncio.run(pq.verify_binding(TransitionedCommittedSubstrate(), transition))


# A reused PqMigrationSigner that observed an unfinalized P-384 -> ML-DSA-65
# transition must recover cleanly back to P-384 rolling if that transition reorgs
# out, for both direct signing and MEV Shield preparation (#52).
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_reused_rolling_signer_recovers_after_transition_reorg(tmp_path):
    import asyncio

    signer, key = rolling_wallet(tmp_path)
    mldsa_pub = bytes(key.public_key)
    mldsa_commit = {"alg": "MlDsa65", "hash": "0x" + pq.commitment(mldsa_pub, "MlDsa65")}
    rolling_at_2 = key.p384_rolling_keypair(2)
    rolling_commit = {"alg": "P384Rolling", "hash": "0x" + bytes(rolling_at_2.commitment).hex()}

    class MutableChainSubstrate:
        def __init__(self, commit, bound=None):
            self.commit = commit
            self.bound = bound

        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "PqCommitmentOf":
                return self.commit
            if storage == "PqKeyOf":
                return self.bound
            return None

    # 1. Signer observes unfinalized MlDsa65 commitment -> switches in memory to ml-dsa-65 reveal.
    chain = MutableChainSubstrate(mldsa_commit)
    asyncio.run(pq.verify_binding(chain, signer))
    assert signer.scheme == "ml-dsa-65"
    assert signer.is_p384_rolling is False
    assert signer.crypto_type == 5

    # 2. Transition reorgs out and chain returns to P384Rolling at index 2 -> same reused signer
    # must restore p384-rolling and sign cleanly without reopening the wallet.
    chain.commit = rolling_commit
    asyncio.run(pq.verify_binding(chain, signer))
    assert signer.scheme == "p384-rolling"
    assert signer.is_p384_rolling is True
    assert signer.is_pq_commitment_reveal is False
    assert signer.crypto_type == 4
    assert signer.cached_index == 2
    rolling_sig = signer.sign(b"post-reorg rolling tx")
    assert len(rolling_sig) == 49 + 96 + 32
    assert rolling_sig[:49] == bytes(rolling_at_2.public_key)

    # 3. Same recovery works even after observing an unfinalized revealed PqKeyOf and then
    # reorging back to P384Rolling under MEV Shield preparation + transition builder.
    chain.commit = None
    chain.bound = {"scheme": "MlDsa65", "public": mldsa_pub}
    asyncio.run(pq.verify_binding(chain, signer))
    assert signer.scheme == "ml-dsa-65"
    assert signer.crypto_type == 3

    chain.commit = rolling_commit
    chain.bound = None
    inner, outer = asyncio.run(pq.prepare_shielded_pq_signers(chain, signer))
    assert signer.scheme == "p384-rolling"
    assert signer.is_p384_rolling is True
    assert signer.crypto_type == 4
    assert outer.crypto_type == 4
    assert inner.crypto_type == 4
    assert outer.sign(b"outer")[:49] == bytes(rolling_at_2.public_key)
    assert inner.sign(b"inner")[:49] == bytes(key.p384_rolling_keypair(3).public_key)

    # Re-building a transition signer on the recovered instance also works.
    chain.commit = mldsa_commit
    asyncio.run(pq.verify_binding(chain, signer))
    chain.commit = rolling_commit
    transition = signer.transition_to_mldsa65()
    assert transition.crypto_type == 7
    assert transition.scheme == "p384-rolling"
    asyncio.run(pq.verify_binding(chain, transition))
    assert transition.cached_index == 2
