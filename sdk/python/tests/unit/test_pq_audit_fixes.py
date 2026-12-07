"""Unit tests for PR #3391 audit fixes across SDK receiving, policy, Sudo, and compat."""

from __future__ import annotations

from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from bittensor import Balance, Client, Policy, PolicyError, intents, sp_core
from bittensor._transport.errors import SubstrateRequestException
from bittensor._transport.interface import SubstrateConnection
from bittensor.receiving import parse_recipient, receiving_address
from bittensor.sp_core import (
    CRYPTO_FALCON512,
    CRYPTO_FALCON1024,
    CRYPTO_HASHED,
    CRYPTO_MLDSA65,
    CRYPTO_MLDSA65_FIXED,
    CRYPTO_SR25519,
    Keypair,
    is_off_curve,
)
from bittensor.wallet import Wallet
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.receiving import off_curve_seed, on_curve_seed


def _wallet_with_seed(tmp_path, name: str, crypto_type: int, seed: bytes) -> Wallet:
    wallet = Wallet(name=name, path=str(tmp_path / "wallets"))
    wallet.regenerate_coldkey(
        seed=seed, crypto_type=crypto_type, use_password=False, overwrite=True, suppress=True
    )
    wallet.regenerate_hotkey(seed=seed, crypto_type=crypto_type, overwrite=True, suppress=True)
    return wallet


def _setup_hashed_chain(
    *, off_curve_auto_register: bool = True, deposit_rao: int = 500_000_000
) -> FakeSubstrate:
    chain = FakeSubstrate()
    chain.seed_default("System", "Account", {"data": {"free": 10**12, "reserved": 0, "frozen": 0}})
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], True)
    chain.seed("HashedAccounts", "HashedAccountRegistrationDeposit", [], deposit_rao)
    chain.seed_constant("HashedAccounts", "RegistrationDeposit", deposit_rao)
    chain.seed_constant("HashedAccounts", "MlDsaRegistrationDeposit", deposit_rao)
    if off_curve_auto_register:
        chain.seed_constant("HashedAccounts", "OffCurveAutoRegister", True)
    return chain


@pytest.mark.asyncio
async def test_finding_3_off_curve_rotating_descriptor_recipient_is_registered_atomically(
    tmp_path,
):
    """Descriptor-based transfers and burned_register keep atomic HashedAccounts.register."""
    chain = _setup_hashed_chain(off_curve_auto_register=True, deposit_rao=250_000_000)
    sender = _wallet_with_seed(tmp_path, "sender", CRYPTO_SR25519, bytes([11]) * 32)
    recipient_kp = Keypair.create_from_seed(off_curve_seed(12, CRYPTO_MLDSA65), CRYPTO_MLDSA65)
    assert is_off_curve(recipient_kp)
    recv_addr = receiving_address(recipient_kp)
    assert recv_addr.startswith("tao_")

    client = Client("local", substrate=chain)
    plan = await client.plan(
        intents.Transfer(dest_ss58=recv_addr, amount_tao=Balance.from_tao(1)),
        sender,
    )
    # Composed call MUST wrap `HashedAccounts.register` + `Balances.transfer_keep_alive` in a batch!
    assert plan.call.module == "Utility"
    assert plan.call.function == "batch_all"
    calls = plan.call.params["calls"]
    assert any(c.module == "HashedAccounts" and c.function == "register" for c in calls)
    assert any(c.module == "Balances" and c.function == "transfer_keep_alive" for c in calls)


@pytest.mark.asyncio
async def test_finding_7_unregistered_off_curve_sender_auto_register_deposit_enforced_by_policy(
    tmp_path,
):
    """First-spend auto-register deposit of an unregistered sender counts toward Policy."""
    deposit_rao = 500_000_000  # 0.5 TAO
    chain = _setup_hashed_chain(off_curve_auto_register=True, deposit_rao=deposit_rao)
    sender = _wallet_with_seed(
        tmp_path, "off_sender", CRYPTO_MLDSA65, off_curve_seed(21, CRYPTO_MLDSA65)
    )
    assert is_off_curve(sender.coldkeypub)
    dest = Keypair.create_from_seed(bytes([22]) * 32, CRYPTO_SR25519).ss58_address

    # Give sender enough for transfer + deposit, with Policy.max_spend_tao below that sum.
    chain.seed(
        "System",
        "Account",
        [sender.coldkeypub.ss58_address],
        {"data": {"free": 5 * 10**9, "reserved": 0, "frozen": 0}},
    )
    client = Client("local", substrate=chain)
    # Transfer 0.2 TAO + 0.5 TAO auto-register deposit = 0.7 TAO > 0.3 TAO max_spend_tao!
    blocked_plan = await client.plan(
        intents.Transfer(dest_ss58=dest, amount_tao=Balance.from_tao(0.2)),
        sender,
        policy=Policy(max_spend_tao=0.3),
    )
    assert blocked_plan.violations
    assert blocked_plan.spend == Balance.from_rao(700_000_000)
    with pytest.raises(PolicyError):
        await client.execute(
            intents.Transfer(dest_ss58=dest, amount_tao=Balance.from_tao(0.2)),
            sender,
            policy=Policy(max_spend_tao=0.3),
        )

    # With sufficient max_spend_tao (>= 0.7 TAO), plan has zero violations.
    plan = await client.plan(
        intents.Transfer(dest_ss58=dest, amount_tao=Balance.from_tao(0.2)),
        sender,
        policy=Policy(max_spend_tao=1.0),
    )
    assert not plan.violations

    # If sender balance is below the auto-register deposit + transfer, preflight blocks it!
    chain.seed(
        "System",
        "Account",
        [sender.coldkeypub.ss58_address],
        {"data": {"free": 300_000_000, "reserved": 0, "frozen": 0}},
    )
    underfunded_plan = await client.plan(
        intents.Transfer(dest_ss58=dest, amount_tao=Balance.from_tao(0.1)),
        sender,
        policy=Policy(max_spend_tao=1.0),
    )
    assert underfunded_plan.violations
    with pytest.raises(PolicyError):
        await client.execute(
            intents.Transfer(dest_ss58=dest, amount_tao=Balance.from_tao(0.1)),
            sender,
            policy=Policy(max_spend_tao=1.0),
        )


def test_finding_13_generate_mnemonic_fallback_without_off_curve_kwarg(monkeypatch):
    """Older bittensor-core bindings without generate_off_curve_mnemonic must not get off_curve=."""
    calls: list[tuple[tuple, dict]] = []
    real_keypair = sp_core.Keypair

    class LegacyKeypair:
        @staticmethod
        def generate_mnemonic(n_words=12):
            return real_keypair.generate_mnemonic(n_words)

        @staticmethod
        def create_from_mnemonic(*args, **kwargs):
            calls.append((args, kwargs))
            if "off_curve" in kwargs:
                raise TypeError(
                    "create_from_mnemonic() got an unexpected keyword argument 'off_curve'"
                )
            return real_keypair.create_from_mnemonic(*args)

    monkeypatch.setattr(sp_core, "Keypair", LegacyKeypair)
    phrase = sp_core.generate_mnemonic_for_crypto_type(12, CRYPTO_HASHED, off_curve=True)
    assert isinstance(phrase, str) and len(phrase.split()) == 12
    assert calls and all("off_curve" not in kwargs for _, kwargs in calls)
    derived = real_keypair.create_from_mnemonic(phrase, CRYPTO_HASHED)
    assert is_off_curve(derived)


@pytest.mark.parametrize(
    "crypto_type",
    [CRYPTO_MLDSA65_FIXED, CRYPTO_FALCON512, CRYPTO_FALCON1024],
)
def test_finding_14_on_curve_fixed_pq_emits_descriptor_receiving_address_and_off_curve_bare_ss58(
    crypto_type,
):
    """On-curve fixed PQ emits `tao_...` descriptor receiving address; off-curve emits bare SS58."""
    on_curve = Keypair.create_from_seed(
        on_curve_seed(31, crypto_type), crypto_type, off_curve=False
    )
    assert not is_off_curve(on_curve)
    on_addr = receiving_address(on_curve)
    assert on_addr.startswith("tao_")
    parsed = parse_recipient(on_addr)
    assert parsed.account == on_curve.ss58_address
    assert parsed.descriptor == bytes(on_curve.hashed_descriptor)

    off_curve = Keypair.create_from_seed(
        off_curve_seed(32, crypto_type), crypto_type, off_curve=True
    )
    assert is_off_curve(off_curve)
    off_addr = receiving_address(off_curve)
    assert off_addr == off_curve.ss58_address
    assert not off_addr.startswith("tao_")


@pytest.mark.asyncio
async def test_finding_12_and_15_interface_gates_auto_register_and_sudo_classification():
    """Interface requires OffCurveAutoRegister + deposit, and denies non-Sudo/with_weight bypass."""
    signer = Keypair.create_from_seed(off_curve_seed(41, CRYPTO_MLDSA65), CRYPTO_MLDSA65)
    assert is_off_curve(signer)

    sub = object.__new__(SubstrateConnection)
    constants: dict[tuple[str, str], object] = {
        ("HashedAccounts", "RegistrationDeposit"): 500_000_000,
        ("HashedAccounts", "MlDsaRegistrationDeposit"): 500_000_000,
    }
    fake_codec = SimpleNamespace(constant=lambda mod, name: constants.get((mod, name)))

    async def _fake_query(module, storage_function, params=None, block_hash=None):
        if (module, storage_function) == ("Sudo", "Key"):
            return signer.ss58_address
        if (module, storage_function) == ("AdminUtils", "HashedAccountsEnabled"):
            return True
        if (module, storage_function) == ("HashedAccounts", "MlDsaAccounts"):
            return None
        if (module, storage_function) == ("HashedAccounts", "HashedAccountRegistrationDeposit"):
            return 500_000_000
        if (module, storage_function) == ("System", "Account"):
            return {"nonce": 0, "data": {"free": 10**12, "reserved": 0, "frozen": 0}}
        return None

    async def _fake_constant(module, name, block_hash=None):
        return constants.get((module, name))

    sub.query = AsyncMock(side_effect=_fake_query)
    sub.constant = AsyncMock(side_effect=_fake_constant)
    sub._runtimes = SimpleNamespace(codec_at=AsyncMock(return_value=fake_codec))

    block_hash = "0x" + "11" * 32

    # Finding #15: Even when signer == Sudo::Key, an ordinary transfer or Utility::with_weight
    # wrapping Sudo::sudo MUST NOT be classified as a Sudo call!
    transfer_call = {
        "call_module": "Balances",
        "call_function": "transfer_keep_alive",
        "call_args": [
            {"name": "dest", "value": signer.ss58_address},
            {"name": "value", "value": 100},
        ],
    }
    assert await sub._is_sudo_key_at(signer.ss58_address, block_hash, call=transfer_call) is False
    sudo_inner = {
        "call_module": "Sudo",
        "call_function": "sudo",
        "call_args": [
            {
                "name": "call",
                "value": {
                    "call_module": "System",
                    "call_function": "remark",
                    "call_args": [{"name": "remark", "value": b"hi"}],
                },
            }
        ],
    }
    assert await sub._is_sudo_key_at(signer.ss58_address, block_hash, call=sudo_inner) is True
    with_weight_call = {
        "call_module": "Utility",
        "call_function": "with_weight",
        "call_args": [
            {"name": "call", "value": sudo_inner},
            {"name": "weight", "value": {"ref_time": 1, "proof_size": 1}},
        ],
    }
    assert (
        await sub._is_sudo_key_at(signer.ss58_address, block_hash, call=with_weight_call) is False
    )

    # Finding #12: Without `HashedAccounts.OffCurveAutoRegister == True`, an unregistered off-curve
    # rotating account sending a normal transfer MUST be rejected instead of assuming auto-register.
    with pytest.raises(SubstrateRequestException, match="registered"):
        await sub._hashed_snapshot_at(signer, block_hash, call=transfer_call)

    # Once `HashedAccounts.OffCurveAutoRegister` is True, AND balance >= deposit, it succeeds and
    # reports `auto_register_deposit_rao == 500_000_000`!
    constants[("HashedAccounts", "OffCurveAutoRegister")] = True
    snap = await sub._hashed_snapshot_at(signer, block_hash, call=transfer_call)
    assert snap.generation == 0
    assert snap.auto_register_deposit_rao == 500_000_000

    # Finding #7: With balance > 0 but < deposit, first-spend auto-register MUST be rejected!
    async def _underfunded_query(module, storage_function, params=None, block_hash=None):
        if (module, storage_function) == ("System", "Account"):
            return {"nonce": 0, "data": {"free": 100_000_000, "reserved": 0, "frozen": 0}}
        return await _fake_query(module, storage_function, params, block_hash)

    sub.query = AsyncMock(side_effect=_underfunded_query)
    with pytest.raises(SubstrateRequestException, match=r"registered|deposit|balance|funds"):
        await sub._hashed_snapshot_at(signer, block_hash, call=transfer_call)
