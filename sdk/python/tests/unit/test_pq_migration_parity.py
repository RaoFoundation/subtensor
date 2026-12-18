"""Unit tests for PQ hotkey support, shielded P-384 rolling, PQ multisig resolution,
external PQ/EIP-191 signers, and mnemonic/SURI/SLH/freeze-escape ZK migration."""

from __future__ import annotations

import asyncio
import json
from io import StringIO
from types import SimpleNamespace
from unittest.mock import Mock

import bittensor_core
import pytest
import typer
from typer.testing import CliRunner

from bittensor import hashed, signing
from bittensor import pq_migration as pq
from bittensor import seed_migration as seed
from bittensor._transport import extrinsics as ex
from bittensor._transport import interface
from bittensor.cli import multisig_helpers as ms_helpers
from bittensor.cli.commands import wallet as wallet_commands
from bittensor.cli.commands.evm import pq as evm_pq
from bittensor.cli.main import app
from bittensor.sp_core import CRYPTO_ED25519, CRYPTO_SR25519, Keypair, ss58_encode
from bittensor.wallet import Wallet

MNEMONIC = "bottom drive obey lake curtain smoke basket hold race lonely fit walk"
ABANDON = (
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
)
EVM = "0x9858EfFD232B4033E47d90003D41EC34EcaEda94"
LEDGER = "5De8b1jPECML4jHRqeHoPonvYZaSufMheRcvGyt3Fhy6xxyk"


# ---------------------------------------------------------------------------
# 1. Hotkey PQ support (SDK + CLI)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("scheme", ["ml-dsa-65", "slh-dsa-shake-128s", "p384-rolling"])
def test_hotkey_pq_wallet_save_resolve_sign_and_status(tmp_path, monkeypatch, scheme):
    seed_bytes = bytes([17]) * 32
    source = Wallet("validator", hotkey="hk1", path=str(tmp_path))
    source.regenerate_coldkey(
        seed=bytes([16]) * 32, use_password=False, suppress=True, overwrite=True
    )
    source.regenerate_hotkey(seed=seed_bytes, use_password=False, suppress=True, overwrite=True)

    pq_dest = Wallet("validator-pq", hotkey="hk1", path=str(tmp_path))
    key = pq.keypair_class(scheme).from_mini_secret(seed_bytes)
    pq.save_wallet(
        key,
        source,
        pq_dest,
        "hotkey-pq-pw",
        pq_key_type=scheme,
        role="hotkey",
    )

    assert pq.is_pq_wallet(pq_dest, "hotkey") is True
    assert pq.is_pq_wallet(pq_dest, "coldkey") is False
    local, linked, fp = pq.local_binding(pq_dest, role="hotkey")
    assert local is True and linked is True
    if scheme != "p384-rolling":
        assert fp == pq.fingerprint(bytes(key.public_key))

    signer = signing.resolve_signer(pq_dest, "hotkey", password="hotkey-pq-pw")
    assert isinstance(signer, pq.PqMigrationSigner)
    assert signer.role == "hotkey"
    assert signer.scheme == scheme
    assert signer.ss58_address == source.hotkeypub.ss58_address
    sig = signer.sign(b"hotkey payload")
    assert len(sig) > 0

    # KeyedWallet carrying a PQ hotkey resolves cleanly too.
    keyed = SimpleNamespace(
        coldkey=source.coldkey,
        coldkeypub=source.coldkeypub,
        hotkey=signer,
        hotkeypub=pq_dest.hotkeypub,
    )
    assert signing.resolve_signer(keyed, "hotkey") is signer

    # `wallet pq-status --hotkey` matches the local PQ hotkey.
    output = SimpleNamespace(detail=Mock(), error=Mock())
    app_ctx = SimpleNamespace(
        wallet=lambda: pq_dest,
        resolve_address=lambda param, addr: addr or source.hotkeypub.ss58_address,
        run=lambda cb: asyncio.run(cb(SimpleNamespace(query=Mock()))),
        output=output,
    )
    if scheme == "slh-dsa-shake-128s":
        chain_reply = ({"scheme": "SlhDsaShake128s", "public": bytes(key.public_key)}, None, False)
    elif scheme == "ml-dsa-65":
        commit_hex = "0x" + pq.commitment(bytes(key.public_key), "MlDsa65")
        chain_reply = (None, {"alg": "MlDsa65", "hash": commit_hex}, False)
    else:
        commit_hex = "0x" + bytes(key.p384_rolling_keypair(0).commitment).hex()
        chain_reply = (None, {"alg": "P384Rolling", "hash": commit_hex}, False)

    async def fake_gather(*_queries):
        return chain_reply

    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _c: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **kw: None)
    monkeypatch.setattr(wallet_commands.asyncio, "gather", fake_gather)
    wallet_commands.pq_status(SimpleNamespace(obj=app_ctx), address=None, hotkey=True)
    fields = output.detail.call_args.args[1]
    assert fields["role"] == "hotkey"
    assert fields["scheme"] == scheme
    assert fields["local_pq_wallet"] is True
    assert fields["local_wallet_match"] is True


def test_wallet_migrate_hotkey_dry_run_and_aliasing(tmp_path, monkeypatch):
    source = Wallet("val", hotkey="hk1", path=str(tmp_path))
    source.regenerate_hotkey(
        seed=bytes([21]) * 32, use_password=False, suppress=True, overwrite=True
    )

    output = SimpleNamespace(detail=Mock(), error=Mock(), alert=Mock(), json_mode=False)
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        hotkey_name="hk1",
        wallet=lambda: source,
        dry_run=True,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(side_effect=AssertionError("confirm must not run on dry_run")),
        run=lambda _cb: (None, None, None, False, None, None),
        output=output,
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _c: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **kw: None)

    # Aliasing same wallet + same hotkey must be rejected with exit code 2.
    with pytest.raises(typer.Exit) as exc:
        wallet_commands.migrate_wallet(
            SimpleNamespace(obj=app_ctx),
            pq_wallet_name="val",
            migration_type="ml-dsa-65",
            seed_stdin=False,
            generate_pq=False,
            zk=False,
            ledger=False,
            address=None,
            derivation_path="m/44'/354'/0'/0'/0'",
            mnemonic_stdin=False,
            passphrase_stdin=False,
            hotkey=True,
            overwrite=True,
        )
    assert exc.value.exit_code == 2
    assert "hotkey" in output.error.call_args.args[0]

    # Distinct destination succeeds in dry_run.
    wallet_commands.migrate_wallet(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="val-pq",
        migration_type="ml-dsa-65",
        seed_stdin=False,
        generate_pq=False,
        zk=False,
        ledger=False,
        address=None,
        derivation_path="m/44'/354'/0'/0'/0'",
        mnemonic_stdin=False,
        passphrase_stdin=False,
        hotkey=True,
        overwrite=False,
    )
    preview = output.detail.call_args.args[1]
    assert preview["dry_run"] is True
    assert preview["address"] == source.hotkeypub.ss58_address


# ---------------------------------------------------------------------------
# 2. Active p384-rolling under MEV Shield
# ---------------------------------------------------------------------------


def test_active_p384_rolling_mev_shield_prepares_consecutive_indices(tmp_path):
    seed_bytes = bytes([25]) * 32
    source = Wallet("roll-src", path=str(tmp_path))
    source.regenerate_coldkey(seed=seed_bytes, use_password=False, suppress=True, overwrite=True)
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(seed_bytes)
    pq_wallet = Wallet("roll-pq", path=str(tmp_path))
    pq.save_wallet(key, source, pq_wallet, "pw", pq_key_type="p384-rolling")

    signer = pq.PqMigrationSigner(pq_wallet, password="pw")
    active_k = key.p384_rolling_keypair(4)
    next_k = key.p384_rolling_keypair(5)
    after_k = key.p384_rolling_keypair(6)

    class Substrate:
        async def query(self, pallet, storage, params):
            assert (pallet, storage) == ("PqKeys", "PqCommitmentOf")
            return {"alg": "P384Rolling", "hash": "0x" + bytes(active_k.commitment).hex()}

    inner, outer = asyncio.run(pq.prepare_shielded_pq_signers(Substrate(), signer))
    assert inner._skip_verify_binding is True
    assert outer._skip_verify_binding is True
    assert outer.crypto_type == 4 and inner.crypto_type == 4

    outer_sig = outer.sign(b"outer-shield-carrier")
    inner_sig = inner.sign(b"inner-shielded-intent")
    assert outer_sig[:49] == bytes(active_k.public_key)
    assert outer_sig[-32:] == bytes(next_k.commitment)
    assert inner_sig[:49] == bytes(next_k.public_key)
    assert inner_sig[-32:] == bytes(after_k.commitment)
    assert signer.cached_index == 6


def test_p384_transition_shielded_payment_info_quotes_v7_inner_and_v4_outer():
    address = bytes([31]) * 32
    ss58 = ss58_encode(address)
    transition_kp = SimpleNamespace(
        is_pq_migration=True,
        is_p384_rolling=True,
        is_p384_transition=True,
        scheme="p384-rolling",
        crypto_type=7,
        public_key=address,
        ss58_address=ss58,
    )
    seen = []

    async def next_for(_addr, *, use_cache=True):
        return 0

    async def query(pallet, storage, params, block_hash=None):
        if storage == "PqCommitmentOf":
            return {"alg": "P384Rolling", "hash": "0x" + "11" * 32}
        return None

    async def sign_without_nonce(call, kp, *, nonce, era=None, signature=None, **_kw):
        seen.append((kp.crypto_type, len(signature)))
        return SimpleNamespace(data=bytes(32))

    async def compose_call(module, fn, params, block_hash=None):
        return SimpleNamespace(data=bytes(32))

    async def rpc_request(_method, _params):
        return "0x00"

    async def codec_at(_bh):
        return object()

    conn = object.__new__(interface.SubstrateConnection)
    conn._nonces = SimpleNamespace(next_for=next_for)
    conn.query = query
    conn.sign_without_nonce_tracking = sign_without_nonce
    conn.compose_call = compose_call
    conn._session = SimpleNamespace(request=rpc_request)
    conn._runtimes = SimpleNamespace(codec_at=codec_at)
    orig_decode = interface.decode_runtime_api_result
    interface.decode_runtime_api_result = lambda *args: {"partial_fee": 1}
    try:
        asyncio.run(conn.get_shielded_payment_info(b"inner-call", transition_kp, period=8))
    finally:
        interface.decode_runtime_api_result = orig_decode
    assert seen == [(7, 49 + 96 + 1 + 32), (4, 49 + 96 + 32)]


# ---------------------------------------------------------------------------
# 3. Multisig fixes (is_pq_required, same-SS58 PQ preference, H160 refs)
# ---------------------------------------------------------------------------


def test_is_pq_required_and_derived_protection_recognize_pq_keys():
    acct_key = ss58_encode(bytes([41]) * 32)
    acct_commit = ss58_encode(bytes([42]) * 32)
    acct_plain = ss58_encode(bytes([43]) * 32)

    class Sub:
        async def constant(self, pallet, name):
            if (pallet, name) == ("HashedAccounts", "MlDsaRegistrationDeposit"):
                return 1
            return None

        async def query(self, pallet, storage, params=None, block_hash=None):
            who = params[0] if params else None
            if (pallet, storage) == ("PqKeys", "PqKeyOf") and who == acct_key:
                return {"scheme": "MlDsa65", "public": b"\x01" * 1952}
            if (pallet, storage) == ("PqKeys", "PqCommitmentOf") and who == acct_commit:
                return {"alg": "MlDsa65", "hash": b"\x02" * 32}
            return None

    sub = Sub()
    assert asyncio.run(hashed.is_pq_required(sub, acct_key)) is True
    assert asyncio.run(hashed.is_pq_required(sub, acct_commit)) is True
    assert asyncio.run(hashed.is_pq_required(sub, acct_plain)) is False

    conn = object.__new__(interface.SubstrateConnection)
    conn.query = sub.query
    assert asyncio.run(conn._requires_pq_derived_protection(acct_key, "0x00")) is True
    assert asyncio.run(conn._requires_pq_derived_protection(acct_commit, "0x00")) is True
    assert asyncio.run(conn._requires_pq_derived_protection(acct_plain, "0x00")) is False


# A local migrated PQ wallet sharing an SS58 with its legacy classical wallet must be
# preferred automatically in multisig selection so invalidated classical keys are never
# picked silently by sort order.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_multisig_prefers_migrated_pq_wallet_over_same_ss58_classical_wallet(tmp_path):
    alice_seed = bytes([51]) * 32
    bob_seed = bytes([52]) * 32
    # Deliberately name classical wallet after PQ wallet alphabetically ("zzz_alice" > "aaa_pq")
    # AND vice-versa ("aaa_bob" < "zzz_bob_pq") to prove priority never depends on sort order.
    alice_classic = Wallet("zzz_alice", path=str(tmp_path))
    alice_classic.regenerate_coldkey(
        seed=alice_seed, use_password=False, suppress=True, overwrite=True
    )
    alice_pq = Wallet("aaa_alice_pq", path=str(tmp_path))
    pq.save_wallet(
        bittensor_core.PqMigrationKeypair.from_mini_secret(alice_seed),
        alice_classic,
        alice_pq,
        "pw",
        pq_key_type="ml-dsa-65",
    )

    bob_classic = Wallet("aaa_bob", path=str(tmp_path))
    bob_classic.regenerate_coldkey(seed=bob_seed, use_password=False, suppress=True, overwrite=True)
    bob_pq = Wallet("zzz_bob_pq", path=str(tmp_path))
    pq.save_wallet(
        bittensor_core.PqMigrationKeypair.from_mini_secret(bob_seed),
        bob_classic,
        bob_pq,
        "pw",
        pq_key_type="ml-dsa-65",
    )
    # Also create a pubkey-only companion for alice to verify PQ+secret > classical+secret > pub.
    alice_watch = Wallet("bbb_alice_watch", path=str(tmp_path))
    alice_watch.regenerate_coldkeypub(
        ss58_address=alice_classic.coldkeypub.ss58_address, overwrite=True
    )

    alice_ss58 = alice_classic.coldkeypub.ss58_address
    bob_ss58 = bob_classic.coldkeypub.ss58_address
    carol_ss58 = ss58_encode(bytes([53]) * 32)
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        assume_yes=True,
        signatory_wallet=None,
        output=SimpleNamespace(message=Mock()),
    )

    # Single local member (alice has 3 wallets sharing alice_ss58): auto-selects PQ wallet!
    picked_name, picked_ss58 = ms_helpers.pick_local_signatory(
        app_ctx, preset="team", signatories=[alice_ss58, carol_ss58]
    )
    assert picked_name == "aaa_alice_pq"
    assert picked_ss58 == alice_ss58

    # Explicit wallet name selection must honor the exact named wallet.
    app_ctx.signatory_wallet = "zzz_alice"
    assert ms_helpers.pick_local_signatory(
        app_ctx, preset="team", signatories=[alice_ss58, carol_ss58]
    ) == ("zzz_alice", alice_ss58)
    app_ctx.signatory_wallet = "aaa_alice_pq"
    assert ms_helpers.pick_local_signatory(
        app_ctx, preset="team", signatories=[alice_ss58, carol_ss58]
    ) == ("aaa_alice_pq", alice_ss58)

    # Default rounds with two local members picks the PQ wallet for BOTH regardless of sort order.
    app_ctx.signatory_wallet = None
    rounds = ms_helpers.plan_default_rounds(
        app_ctx, signatories=[alice_ss58, bob_ss58], threshold=2
    )
    assert rounds == [
        ("aaa_alice_pq", alice_ss58, "wallet"),
        ("zzz_bob_pq", bob_ss58, "wallet"),
    ]

    # Explicit signatory rounds preserve the exact wallet name when given.
    explicit_rounds = ms_helpers.plan_signatory_rounds(
        app_ctx,
        ["zzz_alice", bob_ss58],
        signatories=[alice_ss58, bob_ss58],
        threshold=2,
        preset="team",
    )
    assert explicit_rounds == [
        ("zzz_alice", alice_ss58, "wallet"),
        ("zzz_bob_pq", bob_ss58, "wallet"),
    ]


@pytest.mark.asyncio
async def test_multisig_pins_unregistered_h160_and_picks_local_pq_evm_wallet(tmp_path):
    h160_bytes = bytes.fromhex(EVM[2:])
    mapped_bytes = bytes(bittensor_core.evm_mapped_account(h160_bytes))
    mapped_ss58 = ss58_encode(mapped_bytes, 42)
    other_ss58 = ss58_encode(bytes([61]) * 32, 42)

    evm_wallet = Wallet("pq_evm_member", path=str(tmp_path))
    linked = SimpleNamespace(coldkeypub=Keypair(ss58_address=mapped_ss58))
    pq.save_wallet(
        bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([62]) * 32),
        linked,
        evm_wallet,
        "pw",
        pq_key_type="ml-dsa-65",
        extra_public_metadata={"h160": EVM},
    )

    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        assume_yes=True,
        signatory_wallet=EVM,
        output=SimpleNamespace(message=Mock()),
    )
    from unittest.mock import AsyncMock

    client = SimpleNamespace(
        finalized_block=AsyncMock(return_value=17), query=AsyncMock(return_value=None)
    )
    assert await ms_helpers.pin_h160_signatories(client, [EVM]) == [mapped_ss58]
    client.query.assert_awaited_once_with(("HashedAccounts", "EvmAliases"), [EVM.lower()], block=17)
    assert ms_helpers._soft_resolve_coldkey(app_ctx, EVM) is None
    with pytest.raises(ValueError, match="SS58"):
        ms_helpers.resolve_member_ref(app_ctx, EVM, [mapped_ss58, other_ss58])
    app_ctx.signatory_wallet = mapped_ss58
    assert ms_helpers.pick_local_signatory(
        app_ctx, preset="evm_team", signatories=[mapped_ss58, other_ss58]
    ) == ("pq_evm_member", mapped_ss58)


# ---------------------------------------------------------------------------
# 4. External signers (PQ attach_signature, wallet migrate --generate-pq, EVM EIP-191)
# ---------------------------------------------------------------------------


def test_attach_signature_accepts_external_raw_and_prefixed_pq_signatures():
    address = bytes([71]) * 32
    ss58 = ss58_encode(address)
    call = bytes(range(200)) * 2
    parts = (call, bytes([1]) * 16, bytes([2]) * 32)
    calls: list[tuple[str, int, bytes]] = []

    def make_encoder(kind):
        def _encode(call_data, *, public_key, signature, signature_version, **_kw):
            assert public_key == address
            calls.append((kind, signature_version, signature))
            return b"signed", "0x" + "aa" * 32

        return _encode

    codec = SimpleNamespace(
        spec_version=1,
        transaction_version=1,
        extrinsic_version=4,
        signature_payload_parts=lambda *a, **kw: parts,
        call_data=lambda value: value,
        signed_extension_identifiers=lambda: [],
        encode_pq_commitment_extrinsic=make_encoder("pq"),
        encode_slh_pq_migration_extrinsic=make_encoder("slh"),
    )

    def make_unsigned(crypto_type):
        return ex.prepare_extrinsic(
            codec,
            call,
            address=ss58,
            public_key=address,
            crypto_type=crypto_type,
            era="00",
            nonce=0,
            genesis_hash="0x" + "08" * 32,
            era_block_hash="0x" + "08" * 32,
            _pq_migration=True,
        )

    # Raw 3309B and variant-prefixed ML-DSA-65 (v3).
    raw_ml = bytes([0xAA]) * 3309
    ex.attach_signature(codec, make_unsigned(3), raw_ml)
    ex.attach_signature(codec, make_unsigned(3), bytes([3]) + raw_ml)
    assert calls[-2:] == [("pq", 3, raw_ml), ("pq", 3, raw_ml)]

    # Raw 7856B and variant-prefixed SLH-DSA-SHAKE-128s (v6).
    raw_slh = bytes([0xBB]) * 7856
    ex.attach_signature(codec, make_unsigned(6), raw_slh)
    ex.attach_signature(codec, make_unsigned(6), bytes([6]) + raw_slh)
    assert calls[-2:] == [("slh", 6, raw_slh), ("slh", 6, raw_slh)]

    # External ML-DSA reveal without 32-byte account prefix (v5) and with variant prefix.
    reveal_body = bytes([0xCC]) * (1953 + 3312)
    ex.attach_signature(codec, make_unsigned(5), reveal_body)
    ex.attach_signature(codec, make_unsigned(5), bytes([5]) + reveal_body)
    assert calls[-2:] == [("pq", 5, address + reveal_body), ("pq", 5, address + reveal_body)]

    # Variant-prefixed P-384 rolling (v4) and transition (v7).
    rolling_sig = bytes([0xDD]) * (49 + 96 + 32)
    trans_sig = bytes([0xEE]) * (49 + 96 + 1 + 32)
    ex.attach_signature(codec, make_unsigned(4), bytes([4]) + rolling_sig)
    ex.attach_signature(codec, make_unsigned(7), bytes([7]) + trans_sig)
    assert calls[-2:] == [("pq", 4, rolling_sig), ("pq", 7, trans_sig)]

    # Mismatched 32-byte account prefix must still be rejected.
    with pytest.raises(ValueError, match="linked account"):
        ex.attach_signature(codec, make_unsigned(3), bytes([99]) * 32 + raw_ml)
    with pytest.raises(ValueError, match="linked account"):
        ex.attach_signature(codec, make_unsigned(6), bytes([99]) * 32 + raw_slh)


def test_wallet_migrate_generate_pq_allows_external_signer(tmp_path, monkeypatch):
    ext_kp = Keypair.create_from_seed(bytes([75]) * 32, CRYPTO_SR25519)
    ext_addr = ext_kp.ss58_address
    output = SimpleNamespace(detail=Mock(), error=Mock(), alert=Mock(), json_mode=False)

    async def fake_resolve_wallet(_role):
        return ext_kp

    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        hotkey_name="default",
        signer_backend="vault",
        signer_address=ext_addr,
        uses_external_signer=lambda: True,
        external_signer_address=lambda: ext_addr,
        resolve_signing_wallet=fake_resolve_wallet,
        dry_run=True,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(),
        run=lambda cb: (None, None, None, False, None, None),
        output=output,
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _c: app_ctx)
    wallet_commands.migrate_wallet(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name="ext-pq",
        migration_type="ml-dsa-65",
        seed_stdin=False,
        generate_pq=True,
        zk=False,
        ledger=False,
        address=None,
        derivation_path="m/44'/354'/0'/0'/0'",
        mnemonic_stdin=False,
        passphrase_stdin=False,
        overwrite=False,
    )
    preview = output.detail.call_args.args[1]
    assert preview["dry_run"] is True
    assert preview["address"] == ext_addr
    assert preview["generate_pq"] is True


@pytest.mark.parametrize("scheme", ["ml-dsa-65", "p384-rolling"])
def test_evm_bind_external_eip191_prepare_and_submit(tmp_path, monkeypatch, scheme):
    genesis = bytes([0x42]) * 32
    h160_bytes = bytes.fromhex(EVM[2:])
    mapped = bytes(bittensor_core.evm_mapped_account(h160_bytes))
    alg = "P384Rolling" if scheme == "p384-rolling" else "MlDsa65"
    key_alg = 0 if scheme == "p384-rolling" else 1
    details: list[dict] = []
    submitted: list[tuple[str, str, dict]] = []

    class FakeRaw:
        async def genesis_hash(self):
            return "0x" + genesis.hex()

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def compose_call(self, pallet, fn, params):
            submitted.append((pallet, fn, params))
            return SimpleNamespace(data=b"\x01\x02")

    expected_commit_holder: dict[str, bytes] = {}

    class FakeClient:
        def __init__(self):
            self._substrate = SimpleNamespace(raw=FakeRaw())

        async def query(self, storage, args=None, block_hash=None):
            if storage == ("PqKeys", "EcFrozen"):
                return False
            if block_hash == "0x" + "ff" * 32:
                if storage in (("PqKeys", "PqCommitmentOfH160"), ("PqKeys", "PqCommitmentOf")):
                    return {"alg": alg, "hash": "0x" + expected_commit_holder["hash"].hex()}
                if storage == ("PqKeys", "PqCommitmentAccountOfH160"):
                    return ss58_encode(mapped, 42)
                if storage == ("PqKeys", "PqCommitmentH160OfAccount"):
                    return EVM.lower()
            return None

    client = FakeClient()

    async def fake_resolve_evm_recipient(_sub, _h160):
        return SimpleNamespace(account=ss58_encode(mapped, 42))

    async def fake_submit_unsigned(_client, _call):
        return SimpleNamespace(success=True, block_hash="0x" + "ff" * 32, message="")

    monkeypatch.setattr(evm_pq, "resolve_evm_recipient", fake_resolve_evm_recipient)
    monkeypatch.setattr(evm_pq, "submit_unsigned", fake_submit_unsigned)
    monkeypatch.setattr(evm_pq, "_password", lambda *a, **kw: "ext-evm-pw")

    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        dry_run=False,
        run=lambda fn: asyncio.run(fn(client)),
        confirm=Mock(),
        output=SimpleNamespace(
            json_mode=True,
            alert=Mock(),
            message=Mock(),
            detail=lambda _title, fields: details.append(fields),
            error=Mock(side_effect=lambda *a, **kw: (_ for _ in ()).throw(AssertionError(a))),
        ),
    )

    # Step 1: --prepare-message saves encrypted PQ wallet and emits EIP-191 message.
    evm_pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name=f"ext_{scheme}",
        migration_type=scheme,
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=False,
        passphrase_stdin=False,
        password_stdin=False,
        overwrite=False,
        address=EVM,
        prepare_message=True,
        eth_signature=None,
    )
    step1 = details[-1]
    assert step1["address"] == EVM.lower()
    assert step1["algorithm"] == alg
    assert step1["mnemonic"]
    commit_bytes = bytes.fromhex(step1["commitment"].removeprefix("0x"))
    expected_commit_holder["hash"] = commit_bytes
    expected_msg = bytes(
        bittensor_core.evm_commitment_bind_message(genesis, h160_bytes, key_alg, commit_bytes)
    )
    assert step1["message"] == expected_msg.decode("utf-8")
    assert (tmp_path / f"ext_{scheme}" / "coldkey").is_file()

    # Step 2: submit externally produced 65-byte EIP-191 signature without private key or mnemonic.
    fake_sig = "0x" + "ab" * 65
    evm_pq.bind(
        SimpleNamespace(obj=app_ctx),
        pq_wallet_name=f"ext_{scheme}",
        migration_type=scheme,
        index=None,
        path=None,
        private_key_stdin=False,
        mnemonic_stdin=False,
        passphrase_stdin=False,
        password_stdin=False,
        overwrite=False,
        address=EVM,
        prepare_message=False,
        eth_signature=fake_sig,
    )
    step2 = details[-1]
    assert step2["verified"] is True
    assert step2["address"] == EVM.lower()
    assert step2["algorithm"] == alg
    assert submitted[-1][0] == "PqKeys"
    assert submitted[-1][1] == "bind_h160_with_commitment"
    assert submitted[-1][2]["eth_signature"] == bytes([0xAB]) * 65


# ---------------------------------------------------------------------------
# 5. ZK Mnemonic + SURI + SLH-DSA + Frozen P-384 escape hatch
# ---------------------------------------------------------------------------


def test_substrate_suri_derivation_matches_sp_core():
    sr_ref = Keypair.create_from_uri(f"{MNEMONIC}//Alice/soft//0///secret", CRYPTO_SR25519)
    sr_derived = bytes(
        bittensor_core.derive_substrate_suri_address(MNEMONIC, "secret", "//Alice/soft//0", 0)
    )
    assert sr_derived == bytes(sr_ref.public_key)

    ed_ref = Keypair.create_from_uri(f"{MNEMONIC}//Alice", CRYPTO_ED25519)
    ed_derived = bytes(bittensor_core.derive_substrate_suri_address(MNEMONIC, None, "//Alice", 1))
    assert ed_derived == bytes(ed_ref.public_key)


def test_zk_mnemonic_suri_rotating_offline_and_online_roundtrip(tmp_path, monkeypatch):
    genesis_hex = "0x" + "55" * 32
    suri_path = "//Alice/soft"
    suri_pw = "vault-pass"
    addr_bytes = bytes(
        bittensor_core.derive_substrate_suri_address(MNEMONIC, suri_pw, suri_path, 0)
    )
    target_ss58 = ss58_encode(addr_bytes, 42)
    proof_file = tmp_path / "suri-v1-proof.json"

    prover_calls = []

    def fake_prove(phrase, init_commit, key_alg, genesis_bytes, password, path, address, scheme):
        prover_calls.append((phrase, len(init_commit), key_alg, password, path, address, scheme))
        return b"\xca\xfe\xba\xbe"

    monkeypatch.setattr(bittensor_core, "prove_mnemonic_migration", fake_prove)
    monkeypatch.setattr(seed.sys, "stdin", StringIO(f"{MNEMONIC}\n{suri_pw}\n"))
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "dest-pw")

    offline_out = SimpleNamespace(detail=Mock(), error=Mock())
    offline_ctx = SimpleNamespace(
        output=offline_out,
        wallet_path=str(tmp_path / "wallets"),
        confirm=Mock(),
        run=Mock(side_effect=AssertionError("offline proving must not hit RPC")),
        dry_run=False,
    )
    seed.migrate_seed(
        offline_ctx,
        kind="mini-secret",
        address=target_ss58,
        derivation_path=suri_path,
        pq_wallet_name="suri-v1-pq",
        mnemonic_stdin=True,
        passphrase_stdin=True,
        migration_type="hashed-sr25519",
        genesis_hash=genesis_hex,
        proof_out=proof_file,
        use_mnemonic=True,
        classical_scheme_name="sr25519",
    )
    assert len(prover_calls) == 1
    assert prover_calls[0][1] == 32
    assert prover_calls[0][2] == 3  # KEY_ALG_HASHED_V1_SR25519
    assert prover_calls[0][3] == suri_pw
    assert prover_calls[0][4] == suri_path
    assert prover_calls[0][5] == addr_bytes
    assert prover_calls[0][6] == 0

    pkg = json.loads(proof_file.read_text())
    assert pkg["version"] == 2
    assert pkg["scheme"] == "hashed-sr25519"
    desc_bytes = bytes.fromhex(pkg["descriptor"].removeprefix("0x"))
    assert len(desc_bytes) == 34 and desc_bytes[:2] == b"\x01\x01"
    assert pkg["proof"] == "0xcafebabe"

    # Pre-freeze submission must fail closed when EcFrozen is False.
    class UnfrozenSub:
        async def genesis_hash(self):
            return genesis_hex

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "EcFrozen":
                return False
            return None

    pre_out = SimpleNamespace(detail=Mock(), error=Mock())
    pre_ctx = SimpleNamespace(
        output=pre_out,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=UnfrozenSub())))
        ),
    )
    with pytest.raises(typer.Exit) as exc:
        seed.submit_proof_package(pre_ctx, proof_path=proof_file, expected_kind="mini-secret")
    assert exc.value.exit_code == 1
    assert "EcFrozen" in pre_out.error.call_args.args[0]

    # Submit offline V1 rotating proof package online once EcFrozen is True.
    submitted = []

    class OnlineSub:
        async def genesis_hash(self):
            return genesis_hex

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "EcFrozen":
                return True
            if block_hash == "0x" + "dd" * 32:
                if storage == "MigratedAccounts":
                    return ()
                if storage == "Accounts":
                    return {
                        "descriptor": pq.rotating_descriptor_dict(desc_bytes),
                        "generation": 0,
                        "commitment": desc_bytes[2:],
                    }
            return None

        async def compose_call(self, pallet, fn, params):
            submitted.append((pallet, fn, params))
            return SimpleNamespace(data=b"\x01")

        async def submit_extrinsic(self, _ext, **_kw):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x" + "dd" * 32)

    online_out = SimpleNamespace(detail=Mock(), error=Mock())
    online_ctx = SimpleNamespace(
        output=online_out,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=OnlineSub())))
        ),
    )
    seed.submit_proof_package(online_ctx, proof_path=proof_file, expected_kind="mini-secret")
    assert submitted[0][0] == "PqKeys"
    assert submitted[0][1] == "migrate_with_proof"
    assert submitted[0][2]["descriptor"] == pq.rotating_descriptor_dict(desc_bytes)
    assert online_out.detail.call_args.args[1]["migrated"] is True


# When EcFrozen is active, an account previously committed to P384Rolling must be able
# to escape via ZK proof migration to ml-dsa-65 (commitment) or hashed-sr25519 (V1 rotating),
# while new P384Rolling commitments remain blocked under EcFrozen.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.parametrize("target_scheme", ["ml-dsa-65", "hashed-sr25519"])
def test_frozen_p384_rolling_escape_hatch_via_zk_migration(tmp_path, monkeypatch, target_scheme):
    mini = bytes([88]) * 32
    kp = Keypair.create_from_seed(mini, CRYPTO_SR25519)
    source = Wallet("p384-src", path=str(tmp_path))
    source.regenerate_coldkey(seed=mini, use_password=False, suppress=True, overwrite=True)

    submitted_calls = []
    rotating_seed = bytes(
        bittensor_core.scope_hashed_v1_migration_seed(
            bittensor_core.derive_hashed_v1_migration_seed(mini),
            bytes(kp.public_key),
            bytes.fromhex("77" * 32),
            3,
        )
    )
    rotating_kp = bittensor_core.Keypair.from_migrated_seed(
        rotating_seed, bytes(kp.public_key), pq.rotating_crypto_type("hashed-sr25519")
    )
    rotating_desc = bytes(rotating_kp.hashed_descriptor)

    def fake_prove(_mini, pub, alg, _gen):
        assert alg == (3 if target_scheme == "hashed-sr25519" else 1)
        return b"\x01\x02\x03"

    monkeypatch.setattr(bittensor_core, "migrate_proof", fake_prove)
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "escape-pw")

    class FrozenP384Sub:
        async def genesis_hash(self):
            return "0x" + "77" * 32

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "EcFrozen":
                return True
            if block_hash == "0x" + "aa" * 32 and storage == "PqCommitmentOf":
                return {"alg": "P384Rolling", "hash": "0x" + "99" * 32}
            if block_hash == "0x" + "ee" * 32:
                if target_scheme == "hashed-sr25519":
                    if storage == "MigratedAccounts":
                        return ()
                    if storage == "Accounts":
                        return {
                            "descriptor": pq.rotating_descriptor_dict(rotating_desc),
                            "generation": 0,
                            "commitment": rotating_desc[2:],
                        }
                if target_scheme == "ml-dsa-65" and storage == "PqCommitmentOf":
                    ml_pub = bytes(
                        bittensor_core.PqMigrationKeypair.from_mini_secret(mini).public_key
                    )
                    return {
                        "alg": "MlDsa65",
                        "hash": bytes.fromhex(pq.commitment(ml_pub, "MlDsa65")),
                    }
            return None

        async def compose_call(self, pallet, fn, params):
            submitted_calls.append((pallet, fn, params))
            return SimpleNamespace(data=b"\x01")

        async def submit_extrinsic(self, _ext, **_kw):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x" + "ee" * 32)

    out = SimpleNamespace(detail=Mock(), error=Mock())
    ctx = SimpleNamespace(
        output=out,
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        confirm=Mock(),
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=FrozenP384Sub())))
        ),
    )
    seed.migrate_seed(
        ctx,
        kind="mini-secret",
        address=kp.ss58_address,
        derivation_path="",
        pq_wallet_name=f"escaped-{target_scheme}",
        mnemonic_stdin=False,
        migration_type=target_scheme,
    )
    expected_fn = (
        "migrate_with_proof" if target_scheme == "hashed-sr25519" else "migrate_with_commitment"
    )
    assert submitted_calls == [("PqKeys", expected_fn, submitted_calls[0][2])]
    assert out.detail.call_args.args[1]["bound"] is True

    # New p384-rolling commitment must be rejected while EcFrozen is True.
    err_out = SimpleNamespace(detail=Mock(), error=Mock())
    err_ctx = SimpleNamespace(
        output=err_out,
        wallet_path=str(tmp_path),
        wallet=lambda: source,
        confirm=Mock(),
        dry_run=False,
        run=lambda _cb: ("0x" + "77" * 32, None, None, True),
    )
    with pytest.raises(typer.Exit):
        seed.migrate_seed(
            err_ctx,
            kind="mini-secret",
            address=kp.ss58_address,
            derivation_path="",
            pq_wallet_name="blocked-rolling",
            mnemonic_stdin=False,
            migration_type="p384-rolling",
        )
    assert "EcFrozen" in err_out.error.call_args.args[0]


@pytest.mark.parametrize(
    ("kind", "addr", "path", "expected_fn"),
    [
        ("evm", EVM, "m/44'/60'/0'/0/0", "migrate_h160_with_proof"),
        ("ledger", LEDGER, "m/44'/354'/0'/0'/0'", "migrate_with_seed_proof"),
    ],
)
def test_evm_and_ledger_rotating_use_in_guest_mnemonic_provers(
    tmp_path, monkeypatch, kind, addr, path, expected_fn
):
    prover_name = f"prove_{kind}_mnemonic_migration"
    called = []

    def _fake_prove(phrase, parsed_path, derived, init_commit, alg, genesis, passphrase=""):
        called.append((phrase, len(init_commit), alg, passphrase))
        return b"\xde\xad"

    monkeypatch.setattr(bittensor_core, prover_name, _fake_prove)
    monkeypatch.setattr(seed, "read_mnemonic_and_passphrase", lambda **_kw: (ABANDON, ""))
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "pw")

    submitted = []
    raw_seed = bytes(bittensor_core.bip39_seed_from_mnemonic(ABANDON, ""))
    parsed_path = bittensor_core.parse_bip32_path(path)
    rot_seed = bytes(
        getattr(bittensor_core, f"derive_{kind}_hashed_v1_seed")(raw_seed, parsed_path)
    )
    if kind == "evm":
        derived_h160 = bytes(bittensor_core.derive_evm_address(raw_seed, parsed_path))
        bound_addr = bytes(bittensor_core.evm_mapped_account(derived_h160))
    else:
        bound_addr = bytes(bittensor_core.derive_ledger_address(raw_seed, parsed_path))
    rot_seed = bittensor_core.scope_hashed_v1_migration_seed(
        rot_seed, bound_addr, bytes.fromhex("11" * 32), 3
    )
    rot_kp = bittensor_core.Keypair.from_migrated_seed(
        rot_seed, bound_addr, pq.rotating_crypto_type("hashed-sr25519")
    )
    desc_bytes = bytes(rot_kp.hashed_descriptor)

    class Sub:
        def __init__(self, *, frozen: bool):
            self.frozen = frozen

        async def genesis_hash(self):
            return "0x" + "11" * 32

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if storage == "EcFrozen":
                return self.frozen
            if block_hash == "0x" + "cc" * 32:
                if storage in ("MigratedAccounts", "MigratedH160"):
                    return () if storage == "MigratedAccounts" else ss58_encode(bound_addr, 42)
                if storage == "Accounts":
                    return {
                        "descriptor": pq.rotating_descriptor_dict(desc_bytes),
                        "generation": 0,
                        "commitment": desc_bytes[2:],
                    }
            return None

        async def compose_call(self, pallet, fn, params):
            submitted.append((pallet, fn, params))
            return SimpleNamespace(data=b"\x01")

        async def submit_extrinsic(self, _ext, **_kw):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x" + "cc" * 32)

    # Pre-freeze (EcFrozen == False) must reject before proving.
    pre_out = SimpleNamespace(detail=Mock(), error=Mock())
    pre_ctx = SimpleNamespace(
        output=pre_out,
        wallet_path=str(tmp_path / f"{kind}-pre"),
        confirm=Mock(),
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=Sub(frozen=False))))
        ),
    )
    with pytest.raises(typer.Exit) as exc:
        seed.migrate_seed(
            pre_ctx,
            kind=kind,
            address=addr,
            derivation_path=path,
            pq_wallet_name=f"{kind}-v1-pre",
            mnemonic_stdin=True,
            migration_type="hashed-sr25519",
        )
    assert exc.value.exit_code == 1
    assert "EcFrozen" in pre_out.error.call_args.args[0]
    assert called == []

    # Post-freeze (EcFrozen == True) succeeds and migrates in place to V1 rotating.
    out = SimpleNamespace(detail=Mock(), error=Mock())
    ctx = SimpleNamespace(
        output=out,
        wallet_path=str(tmp_path / kind),
        confirm=Mock(),
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=Sub(frozen=True))))
        ),
    )
    seed.migrate_seed(
        ctx,
        kind=kind,
        address=addr,
        derivation_path=path,
        pq_wallet_name=f"{kind}-v1",
        mnemonic_stdin=True,
        migration_type="hashed-sr25519",
    )
    assert len(called) == 1
    assert called[0] == (ABANDON, 32, 3, "")
    assert submitted[0][0] == "PqKeys"
    assert submitted[0][1] == expected_fn
    assert submitted[0][2]["descriptor"] == pq.rotating_descriptor_dict(desc_bytes)
    assert out.detail.call_args.args[1]["migrated"] is True


def test_wallet_migrate_cli_help_includes_new_flags():
    res = CliRunner().invoke(app, ["wallet", "migrate", "--help"])
    assert res.exit_code == 0, res.output
    for flag in ("--hotkey", "--classical-scheme", "--mnemonic-stdin", "--passphrase-stdin"):
        assert flag in res.output

    evm_bind_help = CliRunner().invoke(app, ["evm", "bind", "--help"])
    assert evm_bind_help.exit_code == 0, evm_bind_help.output
    for flag in ("--address", "--prepare-message", "--eth-signature"):
        assert flag in evm_bind_help.output
