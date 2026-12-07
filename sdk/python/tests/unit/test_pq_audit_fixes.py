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


@pytest.mark.asyncio
async def test_round2_finding_7_preflight_proxy_and_combined_sender_recipient_reserves(tmp_path):
    """Unregistered off-curve sender deposit is scoped to fee_payer and not dropped on setup."""
    deposit_rao = 500_000_000  # 0.5 TAO
    chain = _setup_hashed_chain(off_curve_auto_register=True, deposit_rao=deposit_rao)
    sender = _wallet_with_seed(
        tmp_path, "off_sender_r2", CRYPTO_MLDSA65, off_curve_seed(51, CRYPTO_MLDSA65)
    )
    real = Keypair.create_from_seed(bytes([52]) * 32, CRYPTO_SR25519).ss58_address
    dest_sr = Keypair.create_from_seed(bytes([53]) * 32, CRYPTO_SR25519).ss58_address

    # 1. Proxied transfer where real holds 10 TAO (pays 2 TAO transfer) and off-curve proxy
    #    signer holds 1 TAO (enough for 0.5 TAO sender auto-register + fee + ED, NOT 2 TAO!).
    chain.seed(
        "Proxy",
        "Proxies",
        [real],
        ([{"delegate": sender.coldkeypub.ss58_address, "proxy_type": "Any", "delay": 0}], 0),
    )
    chain.seed(
        "System",
        "Account",
        [real],
        {"data": {"free": 10 * 10**9, "reserved": 0, "frozen": 0}},
    )
    chain.seed(
        "System",
        "Account",
        [sender.coldkeypub.ss58_address],
        {"data": {"free": 1 * 10**9, "reserved": 0, "frozen": 0}},
    )
    client = Client("local", substrate=chain)
    proxied_plan = await client.plan(
        intents.Transfer(dest_ss58=dest_sr, amount_tao=Balance.from_tao(2.0)),
        sender,
        proxy_for=real,
    )
    assert not proxied_plan.violations, (
        f"proxied transfer should not charge real's transfer amount against proxy fee_payer: "
        f"{proxied_plan.violations}"
    )

    # 2. Direct transfer from unregistered off-curve sender to unregistered on-curve hashed
    #    recipient: BOTH sender auto-register (0.5 TAO) AND recipient setup (0.5 TAO) + transfer
    #    (0.5 TAO) = 1.5 TAO must be required! Funding only 1.1 TAO MUST block in preflight.
    on_curve_dest = Keypair.create_from_seed(on_curve_seed(54, CRYPTO_HASHED), CRYPTO_HASHED)
    dest_recv = receiving_address(on_curve_dest)
    chain.seed(
        "System",
        "Account",
        [sender.coldkeypub.ss58_address],
        {"data": {"free": 1_100_000_000, "reserved": 0, "frozen": 0}},
    )
    combined_plan = await client.plan(
        intents.Transfer(dest_ss58=dest_recv, amount_tao=Balance.from_tao(0.5)),
        sender,
    )
    assert combined_plan.violations, (
        "recipient registration preflight must NOT drop sender_auto_register_deposit_rao"
    )


@pytest.mark.asyncio
async def test_round2_finding_8_wallet_registration_accounts_for_unregistered_off_curve_payer(
    tmp_path,
):
    """Unregistered off-curve rotating payer's own first-spend reserve counts toward cap/balance."""
    deposit_rao = 500_000_000
    chain = _setup_hashed_chain(off_curve_auto_register=True, deposit_rao=deposit_rao)
    chain.mev_key = bytes([0x33]) * 1184
    payer = _wallet_with_seed(
        tmp_path, "off_payer", CRYPTO_MLDSA65, off_curve_seed(61, CRYPTO_MLDSA65)
    )
    target = _wallet_with_seed(
        tmp_path, "on_target", CRYPTO_MLDSA65, on_curve_seed(62, CRYPTO_MLDSA65)
    )
    chain.seed(
        "System",
        "Account",
        [payer.coldkeypub.ss58_address],
        {"data": {"free": 10 * 10**9, "reserved": 0, "frozen": 0}},
    )
    client = Client("local", substrate=chain)
    from bittensor.wallet_registration import WalletRegistrationError

    # Target coldkey (0.5 TAO) + unregistered off-curve payer (0.5 TAO) = 1.0 TAO total,
    # so a cap of 0.5 TAO MUST reject.
    with pytest.raises(WalletRegistrationError, match="exceeds the approved maximum") as exc:
        await client.register_wallet(
            target,
            payer=payer,
            roles=("coldkey",),
            max_registration_deposit=Balance.from_rao(deposit_rao),
        )
    assert exc.value.quote is not None
    assert exc.value.quote.deposit == Balance.from_rao(2 * deposit_rao)


def test_round2_finding_11_python_fallback_matches_zip215_negative_zero_y():
    """Pure-Python _decompresses_edwards_y matches curve25519-dalek ZIP-215 on negative-zero y."""
    neg_zero_1 = bytes([0x01] + [0x00] * 30 + [0x80])
    neg_zero_2 = bytes([0xEC] + [0xFF] * 31)
    for vec in (neg_zero_1, neg_zero_2):
        assert sp_core._decompresses_edwards_y(vec) is True
        assert sp_core.rejects_legacy_public_keys(vec) is False


@pytest.mark.asyncio
async def test_round3_finding_2_unshielded_fixed_pq_checks_registration_without_nonce_leak():
    """Unshielded on-curve fixed-PQ signing validates MlDsaAccounts before reserving a nonce."""
    from bittensor.hashed import descriptor_value

    kp = Keypair.create_from_seed(bytes([71]) * 32, CRYPTO_MLDSA65_FIXED, off_curve=False)
    assert not is_off_curve(kp)
    block_hash = "0x" + "aa" * 32
    sub = object.__new__(SubstrateConnection)
    sub.ss58_format = 42
    ml_state: dict[str, object] = {}
    sudo_key: list[str | None] = [None]

    class _NonceTracker:
        def __init__(self) -> None:
            self.calls = 0

        async def next_for(self, _address: str) -> int:
            self.calls += 1
            return 0

        def pin(self, _address: str, _nonce: int) -> None:
            pass

    class _Codec:
        spec_version = 500

        def constant(self, pallet: str, name: str):
            if pallet == "HashedAccounts" and name == "MldsaAccountProfiles":
                return "0x0405"
            return None

    class _Runtimes:
        async def codec_at(self, _block_hash):
            return _Codec()

    async def _query(pallet, item, params=None, block_hash=None):
        if pallet == "AdminUtils" and item == "HashedAccountsEnabled":
            return True
        if pallet == "HashedAccounts" and item == "MlDsaAccounts":
            return ml_state.get(params[0]) if params else None
        if pallet == "Sudo" and item == "Key":
            return sudo_key[0]
        return None

    sub._nonces = _NonceTracker()  # type: ignore[assignment]
    sub._runtimes = _Runtimes()  # type: ignore[assignment]
    sub.get_chain_finalised_head = AsyncMock(return_value=block_hash)  # type: ignore[method-assign]
    sub.query = _query  # type: ignore[method-assign]
    sub._normalize_era_at = AsyncMock(return_value=("00", block_hash))  # type: ignore[method-assign]
    sub.genesis_hash = AsyncMock(return_value=block_hash)  # type: ignore[method-assign]

    ordinary_call = {
        "call_module": "System",
        "call_function": "remark",
        "call_args": [{"name": "remark", "value": b"hi"}],
    }

    # 1. Unregistered on-curve fixed-PQ ordinary call MUST fail before touching nonce cache.
    with pytest.raises(SubstrateRequestException, match="not registered"):
        await sub.create_signed_extrinsic(ordinary_call, kp)
    assert sub._nonces.calls == 0

    with pytest.raises(SubstrateRequestException, match="not registered"):
        await sub.sign_without_nonce_tracking(ordinary_call, kp, nonce=0)

    # 2. Mismatched on-chain descriptor MUST fail before touching nonce cache.
    other_kp = Keypair.create_from_seed(bytes([72]) * 32, CRYPTO_MLDSA65_FIXED, off_curve=False)
    ml_state[kp.ss58_address] = {"descriptor": descriptor_value(bytes(other_kp.hashed_descriptor))}
    with pytest.raises(SubstrateRequestException, match="does not match this wallet"):
        await sub.create_signed_extrinsic(ordinary_call, kp)
    assert sub._nonces.calls == 0

    # 3. Direct Sudo call as unregistered on-curve fixed-PQ Sudo::Key passes registration guard.
    ml_state.clear()
    sudo_key[0] = kp.ss58_address
    sudo_call = {
        "call_module": "Sudo",
        "call_function": "sudo",
        "call_args": [{"name": "call", "value": ordinary_call}],
    }
    await sub._check_stateless_pq_registration(kp, block_hash, call=sudo_call, codec=_Codec())

    # 4. Matching registered descriptor passes registration guard for ordinary calls too.
    sudo_key[0] = None
    ml_state[kp.ss58_address] = {"descriptor": descriptor_value(bytes(kp.hashed_descriptor))}
    await sub._check_stateless_pq_registration(kp, block_hash, call=ordinary_call, codec=_Codec())


@pytest.mark.asyncio
async def test_round3_finding_3_cli_and_helper_quote_unregistered_off_curve_payer(tmp_path):
    """Unregistered off-curve rotating payer deposit is quoted so CLI cap matches register."""
    from bittensor.hashed import descriptor_value
    from bittensor.wallet_registration import (
        payer_registration_deposit_type,
        registration_deposit_for_types,
    )

    deposit_rao = 500_000_000
    chain = _setup_hashed_chain(off_curve_auto_register=True, deposit_rao=deposit_rao)
    chain.mev_key = bytes([0x33]) * 1184
    off_payer = _wallet_with_seed(
        tmp_path, "off_payer_cli", CRYPTO_MLDSA65, off_curve_seed(75, CRYPTO_MLDSA65)
    )
    on_payer = _wallet_with_seed(
        tmp_path, "on_payer_cli", CRYPTO_MLDSA65, on_curve_seed(76, CRYPTO_MLDSA65)
    )
    target = _wallet_with_seed(
        tmp_path, "on_target_cli", CRYPTO_MLDSA65, on_curve_seed(77, CRYPTO_MLDSA65)
    )
    chain.seed(
        "System",
        "Account",
        [off_payer.coldkeypub.ss58_address],
        {"data": {"free": 10 * 10**9, "reserved": 0, "frozen": 0}},
    )
    client = Client("local", substrate=chain)

    # 1. Unregistered off-curve rotating payer returns its own crypto_type.
    payer_kind = await payer_registration_deposit_type(client, off_payer.coldkeypub)
    assert payer_kind == CRYPTO_MLDSA65
    quoted = await registration_deposit_for_types(client, (CRYPTO_MLDSA65, payer_kind))
    assert quoted == Balance.from_rao(2 * deposit_rao)

    # 2. Unregistered on-curve payer fails early before key generation / prompt.
    with pytest.raises(ValueError, match="must already be registered in finalized state"):
        await payer_registration_deposit_type(client, on_payer.coldkeypub)

    # 3. Unregistered self-registering coldkey fails early.
    with pytest.raises(ValueError, match="cannot pay for its own registration"):
        await payer_registration_deposit_type(
            client, off_payer.coldkeypub, self_registering_coldkey=True
        )

    # 4. Once payer is registered on-chain, payer_registration_deposit_type returns None.
    chain.seed(
        "HashedAccounts",
        "MlDsaAccounts",
        [off_payer.coldkeypub.ss58_address],
        {
            "descriptor": descriptor_value(bytes(off_payer.coldkeypub.hashed_descriptor)),
            "generation": 1,
        },
    )
    assert await payer_registration_deposit_type(client, off_payer.coldkeypub) is None

    # 5. End-to-end check: when off_payer is unregistered, the quoted total (2 * deposit_rao)
    #    equals register_wallet's quote.deposit (no "exceeds the approved maximum" failure!).
    chain.seed("HashedAccounts", "MlDsaAccounts", [off_payer.coldkeypub.ss58_address], None)
    payer_kind2 = await payer_registration_deposit_type(client, off_payer.coldkeypub)
    assert payer_kind2 == CRYPTO_MLDSA65
    approved_cap = await registration_deposit_for_types(client, (CRYPTO_MLDSA65, payer_kind2))
    seen_quotes = []

    def _reject_after_quote(quote):
        seen_quotes.append(quote)
        return False

    from bittensor.wallet_registration import WalletRegistrationError

    with pytest.raises(WalletRegistrationError, match="declined"):
        await client.register_wallet(
            target,
            payer=off_payer,
            roles=("coldkey",),
            max_registration_deposit=approved_cap,
            on_registration_sponsorship=_reject_after_quote,
        )
    assert len(seen_quotes) == 1
    assert seen_quotes[0].deposit == approved_cap


@pytest.mark.asyncio
async def test_external_audit_medium10_unregistered_off_curve_sender_prepends_deposit_ceiling(
    tmp_path,
):
    """Medium #10: Unregistered off-curve rotating sender wraps outer call with deposit ceiling."""
    from bittensor.executor import _compose_intent_call

    deposit_rao = 500_000_000
    chain = _setup_hashed_chain(off_curve_auto_register=True, deposit_rao=deposit_rao)
    sender = _wallet_with_seed(
        tmp_path, "off_sender_m10", CRYPTO_MLDSA65, off_curve_seed(81, CRYPTO_MLDSA65)
    )
    dest = Keypair.create_from_seed(bytes([82]) * 32, CRYPTO_SR25519).ss58_address
    chain.seed(
        "System",
        "Account",
        [sender.coldkeypub.ss58_address],
        {"data": {"free": 10 * 10**9, "reserved": 0, "frozen": 0}},
    )

    call, extras = await _compose_intent_call(
        chain,
        intents.Transfer(dest_ss58=dest, amount_tao=Balance.from_tao(1.0)),
        sender,
    )
    assert extras["sender_auto_register_deposit_rao"] == deposit_rao
    assert (call.module, call.function) == ("Utility", "batch_all")
    batch_calls = call.params["calls"]
    assert len(batch_calls) == 2
    first = batch_calls[0]
    assert (first.module, first.function) == (
        "HashedAccounts",
        "check_registration_deposit",
    )
    assert first.params["max_deposit"] == deposit_rao


@pytest.mark.asyncio
async def test_external_audit_medium11_sdk_sudo_classifier_depth_and_protected_derivative_parity():
    """Medium #11: Python Sudo classifier matches runtime depth-8 and derivative parent rules."""
    from bittensor._transport.interface import SubstrateConnection
    from bittensor.sp_core import CRYPTO_MLDSA65_FIXED, CRYPTO_SR25519

    sub = SubstrateConnection.__new__(SubstrateConnection)
    block_hash = "0x" + "11" * 32

    classical_signer = Keypair.create_from_seed(bytes([83]) * 32, CRYPTO_SR25519)
    pq_signer = Keypair.create_from_seed(off_curve_seed(84, CRYPTO_MLDSA65), CRYPTO_MLDSA65)
    on_curve_fixed = Keypair.create_from_seed(
        on_curve_seed(85, CRYPTO_MLDSA65_FIXED), CRYPTO_MLDSA65_FIXED, off_curve=False
    )

    # 1. Depth cap = 8: 7 batch_all wrappers (depth 7) pass; 8 wrappers (depth 8) fail.
    sudo_leaf = {
        "call_module": "Sudo",
        "call_function": "sudo",
        "call_args": [
            {
                "name": "call",
                "value": {
                    "call_module": "System",
                    "call_function": "remark",
                    "call_args": [{"name": "remark", "value": b"ok"}],
                },
            }
        ],
    }

    def _wrap_batch(call_dict, times):
        out = call_dict
        for _ in range(times):
            out = {
                "call_module": "Utility",
                "call_function": "batch_all",
                "call_args": [{"name": "calls", "value": [out]}],
            }
        return out

    storage: dict[tuple[str, str, tuple], object] = {
        ("Sudo", "Key", ()): classical_signer.ss58_address,
    }

    async def _fake_query(module, storage_function, params=None, block_hash=None):
        return storage.get((module, storage_function, tuple(params or ())))

    sub.query = AsyncMock(side_effect=_fake_query)

    class _Codec:
        def decode_call(self, raw):
            return raw

        def constant(self, module, name):
            return None

    assert (
        await sub._sudo_override_mode_at(
            classical_signer.ss58_address,
            block_hash,
            call=_wrap_batch(sudo_leaf, 7),
            codec=_Codec(),
        )
        == "full"
    )
    assert (
        await sub._sudo_override_mode_at(
            classical_signer.ss58_address,
            block_hash,
            call=_wrap_batch(sudo_leaf, 8),
            codec=_Codec(),
        )
        == "none"
    )

    # 2. `Utility.as_protected_derivative`: classical and unregistered on-curve fixed PQ parents
    #    MUST be rejected; rotating PQ outer signer (`pq_outer_signer=True`) succeeds!
    for signer_kp, pq_outer, expected in [
        (classical_signer, False, "none"),
        (on_curve_fixed, False, "none"),
        (pq_signer, True, "full"),
    ]:
        child = sub._derivative_ss58(signer_kp.ss58_address, 0, safe=False)
        storage[("Sudo", "Key", ())] = child
        prot_call = {
            "call_module": "Utility",
            "call_function": "as_protected_derivative",
            "call_args": [
                {"name": "index", "value": 0},
                {"name": "call", "value": sudo_leaf},
            ],
        }
        mode = await sub._sudo_override_mode_at(
            signer_kp.ss58_address,
            block_hash,
            call=prot_call,
            codec=_Codec(),
            pq_outer_signer=pq_outer,
        )
        assert mode == expected, f"expected {expected} for pq_outer={pq_outer}, got {mode}"

    # 3. `Utility.as_derivative` allows `StatelessPqAuthorities` parent (matching runtime
    #    `HashedDerivedPolicy::requires_protection`), while blocking `MlDsaAccounts` parent.
    stateless_child = sub._derivative_ss58(pq_signer.ss58_address, 1, safe=False)
    storage[("Sudo", "Key", ())] = stateless_child
    storage[("HashedAccounts", "StatelessPqAuthorities", (pq_signer.ss58_address,))] = True
    as_deriv_call = {
        "call_module": "Utility",
        "call_function": "as_derivative",
        "call_args": [
            {"name": "index", "value": 1},
            {"name": "call", "value": sudo_leaf},
        ],
    }
    assert (
        await sub._sudo_override_mode_at(
            pq_signer.ss58_address,
            block_hash,
            call=as_deriv_call,
            codec=_Codec(),
            pq_outer_signer=True,
        )
        == "full"
    )
    storage[("HashedAccounts", "MlDsaAccounts", (pq_signer.ss58_address,))] = {"generation": 0}
    assert (
        await sub._sudo_override_mode_at(
            pq_signer.ss58_address,
            block_hash,
            call=as_deriv_call,
            codec=_Codec(),
            pq_outer_signer=True,
        )
        == "none"
    )


@pytest.mark.asyncio
async def test_external_audit_medium12_shielded_snapshot_ignores_per_call_auto_register_quote():
    """Medium #12: Pinned authority snapshot matches even when outer Shield Sudo has 0 deposit."""
    from bittensor._transport.contract import HashedSigningSnapshot

    base = HashedSigningSnapshot(
        block_hash="0x" + "aa" * 32,
        address="5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
        crypto_type=CRYPTO_MLDSA65,
        descriptor=b"\x02\x04" + b"\x11" * 64,
        generation=0,
        commitment=b"\x11" * 64,
        nonce=0,
        auto_register_deposit_rao=500_000_000,
    )
    outer_sudo_carrier = HashedSigningSnapshot(
        block_hash=base.block_hash,
        address=base.address,
        crypto_type=base.crypto_type,
        descriptor=base.descriptor,
        generation=base.generation,
        commitment=base.commitment,
        nonce=base.nonce,
        auto_register_deposit_rao=0,
    )
    assert base != outer_sudo_carrier
    assert base.same_authority(outer_sudo_carrier)
    assert not base.same_authority(
        HashedSigningSnapshot(
            block_hash=base.block_hash,
            address=base.address,
            crypto_type=base.crypto_type,
            descriptor=base.descriptor,
            generation=1,
            commitment=base.commitment,
            nonce=base.nonce,
            auto_register_deposit_rao=0,
        )
    )


@pytest.mark.asyncio
async def test_post_audit_high2_deposit_ceilings_and_shield_carrier_policy_enforcement(
    monkeypatch,
):
    """High #2: direct pow_register and configurable zero quotes bind check_registration_deposit;
    Shield preflight/Policy.max_spend_tao enforces the carrier's auto-register deposit and
    refuses to sign a higher deposit than approved."""
    import bittensor.executor as executor_mod
    from bittensor._generated.calls import Call
    from bittensor._transport.interface import HashedSigningSnapshot
    from bittensor.executor import (
        Executor,
        ExtrinsicResult,
        _compose_intent_call,
        _with_sender_auto_register_deposit_guard,
    )
    from bittensor.intents.registration import PowRegister

    chain = FakeSubstrate()
    deposit_rao = 500_000_000
    chain.seed("HashedAccounts", "HashedAccountRegistrationDeposit", [], deposit_rao)
    chain.seed_constant("HashedAccounts", "OffCurveAutoRegister", True)
    chain.seed_constant("Balances", "ExistentialDeposit", 500)

    # 1. Direct pow_register and configurable zero quote MUST bind check_registration_deposit.
    pow_call = await chain.compose(
        Call("SubtensorModule", "pow_register", {"netuid": 1, "block_number": 1, "nonce": 0})
    )
    guarded_pow = await _with_sender_auto_register_deposit_guard(
        chain, pow_call, deposit_rao, configurable=True
    )
    assert (guarded_pow.module, guarded_pow.function) == ("Utility", "batch_all")
    assert (guarded_pow.params["calls"][0].module, guarded_pow.params["calls"][0].function) == (
        "HashedAccounts",
        "check_registration_deposit",
    )
    assert guarded_pow.params["calls"][0].params["max_deposit"] == deposit_rao
    assert (guarded_pow.params["calls"][1].module, guarded_pow.params["calls"][1].function) == (
        "SubtensorModule",
        "pow_register",
    )

    signer = Keypair.create_from_seed(off_curve_seed(91, CRYPTO_MLDSA65), CRYPTO_MLDSA65)
    classical_hk = Keypair.create_from_seed(bytes([7]) * 32)
    wallet = SimpleNamespace(coldkey=signer, coldkeypub=signer, hotkey=signer, hotkeypub=signer)

    # Configurable zero quote on direct submission binds check_registration_deposit(max_deposit=0).
    chain.seed("HashedAccounts", "HashedAccountRegistrationDeposit", [], 0)
    zero_call, zero_extras = await _compose_intent_call(
        chain, intents.Transfer(classical_hk.ss58_address, Balance.from_rao(0)), wallet
    )
    assert (zero_call.module, zero_call.function) == ("Utility", "batch_all")
    assert (zero_call.params["calls"][0].module, zero_call.params["calls"][0].function) == (
        "HashedAccounts",
        "check_registration_deposit",
    )
    assert zero_call.params["calls"][0].params["max_deposit"] == 0
    assert zero_extras.get("sender_auto_register_deposit_rao", 0) == 0

    # Configurable zero quote on PowRegister from unregistered off-curve rotating sender binds 0.
    pow_intent = PowRegister(
        netuid=1, work_block=1, nonce=0, work_hex="00" * 32, hotkey_ss58=classical_hk.ss58_address
    )
    pow_composed, _ = await _compose_intent_call(chain, pow_intent, wallet)
    assert (pow_composed.module, pow_composed.function) == ("Utility", "batch_all")
    assert (pow_composed.params["calls"][0].module, pow_composed.params["calls"][0].function) == (
        "HashedAccounts",
        "check_registration_deposit",
    )
    assert pow_composed.params["calls"][0].params["max_deposit"] == 0
    assert (pow_composed.params["calls"][1].module, pow_composed.params["calls"][1].function) == (
        "SubtensorModule",
        "pow_register",
    )

    # Restore non-zero deposit for Shield carrier tests.
    chain.seed("HashedAccounts", "HashedAccountRegistrationDeposit", [], deposit_rao)
    chain.seed("System", "Account", [signer.ss58_address], {"data": {"free": 10_000_000_000}})
    monkeypatch.setattr(
        executor_mod._core,
        "encrypt_mlkem768",
        lambda _pk, _pt, include_key_hash=True: b"\x00" * 64,
    )
    chain.mev_next_key = AsyncMock(return_value=b"\x00" * 1184)
    snap = HashedSigningSnapshot(
        block_hash="0x" + "cc" * 32,
        address=signer.ss58_address,
        crypto_type=CRYPTO_MLDSA65,
        descriptor=bytes(signer.hashed_descriptor),
        generation=0,
        commitment=bytes(signer.hashed_descriptor)[2:],
        nonce=0,
        auto_register_deposit_rao=deposit_rao,
    )
    chain.prepare_hashed_snapshot = AsyncMock(return_value=snap)
    chain.sign_extrinsic = AsyncMock(return_value=(b"\x01\x02\x03\x04", "0x" + "dd" * 32))
    submitted_calls: list[object] = []

    async def _fake_submit(call, keypair, **kwargs):
        submitted_calls.append(call)
        return ExtrinsicResult(
            success=True,
            block_hash="0x" + "ff" * 32,
        )

    chain.submit = AsyncMock(side_effect=_fake_submit)
    inner_call = await chain.compose(Call("System", "remark", {"remark": b"hi"}))
    await Executor(chain)._submit_encrypted_call(
        inner_call,
        signer,
        {},
        period=8,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert len(submitted_calls) == 1
    outer = submitted_calls[0]
    assert (outer.module, outer.function) == ("Utility", "batch_all")
    outer_calls = outer.params["calls"]
    assert len(outer_calls) == 2
    assert (outer_calls[0].module, outer_calls[0].function) == (
        "HashedAccounts",
        "check_registration_deposit",
    )
    assert outer_calls[0].params["max_deposit"] == deposit_rao
    assert (outer_calls[1].module, outer_calls[1].function) == ("MevShield", "submit_encrypted")

    # 3. Delegated Sudo via Shield: inner call is Sudo-exempt (0 deposit) while outer
    #    MevShield.submit_encrypted carrier is NOT Sudo-exempt and owes `deposit_rao` (0.5 TAO).
    #    Policy(max_spend_tao=0.1) MUST reject BEFORE signing!
    async def _sudo_only_for_inner(_signer, _head, *, call=None, **_kwargs):
        return getattr(call, "module", None) != "MevShield"

    chain._is_sudo_key_at = _sudo_only_for_inner
    submitted_calls.clear()
    with pytest.raises(PolicyError):
        await Executor(chain).submit_shielded(
            intents.Transfer(classical_hk.ss58_address, Balance.from_rao(0)),
            wallet,
            policy=Policy(max_spend_tao=0.1),
            wait_for_inclusion=False,
            wait_for_finalization=False,
        )
    assert not submitted_calls

    # With a sufficient Policy(max_spend_tao=1.0), plan approves 0.5 TAO and binds 0.5 TAO.
    delegated_snap = HashedSigningSnapshot(
        block_hash="0x" + "cc" * 32,
        address=signer.ss58_address,
        crypto_type=CRYPTO_MLDSA65,
        descriptor=bytes(signer.hashed_descriptor),
        generation=0,
        commitment=bytes(signer.hashed_descriptor)[2:],
        nonce=0,
        auto_register_deposit_rao=0,
    )
    chain.prepare_hashed_snapshot = AsyncMock(return_value=delegated_snap)
    await Executor(chain).submit_shielded(
        intents.Transfer(classical_hk.ss58_address, Balance.from_rao(0)),
        wallet,
        policy=Policy(max_spend_tao=1.0),
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert len(submitted_calls) == 1
    delegated_outer = submitted_calls[0]
    assert (delegated_outer.module, delegated_outer.function) == ("Utility", "batch_all")
    d_calls = delegated_outer.params["calls"]
    assert (d_calls[0].module, d_calls[0].function) == (
        "HashedAccounts",
        "check_registration_deposit",
    )
    assert d_calls[0].params["max_deposit"] == deposit_rao
    assert (d_calls[1].module, d_calls[1].function) == ("MevShield", "submit_encrypted")

    # 4. If deposit increases AFTER policy approval, _submit_encrypted_call MUST refuse to sign!
    submitted_calls.clear()
    chain.seed("HashedAccounts", "HashedAccountRegistrationDeposit", [], deposit_rao * 4)
    with pytest.raises(PolicyError, match="registration deposit increased"):
        await Executor(chain)._submit_encrypted_call(
            inner_call,
            signer,
            {"shield_carrier_auto_register_deposit_rao": deposit_rao},
            period=8,
            wait_for_inclusion=False,
            wait_for_finalization=False,
        )
    assert not submitted_calls

    # 5. Configurable zero deposit on Shield carrier STILL binds check_registration_deposit(0).
    chain.seed("HashedAccounts", "HashedAccountRegistrationDeposit", [], 0)
    await Executor(chain)._submit_encrypted_call(
        inner_call,
        signer,
        {"shield_carrier_auto_register_deposit_rao": 0},
        period=8,
        wait_for_inclusion=False,
        wait_for_finalization=False,
    )
    assert len(submitted_calls) == 1
    zero_outer = submitted_calls[0]
    assert (zero_outer.module, zero_outer.function) == ("Utility", "batch_all")
    assert zero_outer.params["calls"][0].params["max_deposit"] == 0


@pytest.mark.asyncio
async def test_post_audit_medium4_stateless_pq_derivative_and_frozen_ed_reserve_check():
    """Medium #4: StatelessPqAuthorities does not force protected derivative on as_derivative,
    and can_reserve_registration_deposit enforces free >= deposit + max(frozen, ED)."""
    from bittensor._transport.interface import SubstrateConnection
    from bittensor.sp_core import CRYPTO_MLDSA65_FIXED

    sub = SubstrateConnection.__new__(SubstrateConnection)
    block_hash = "0x" + "22" * 32
    stateless_parent = Keypair.create_from_seed(
        on_curve_seed(92, CRYPTO_MLDSA65_FIXED), CRYPTO_MLDSA65_FIXED, off_curve=False
    )

    storage: dict[tuple[str, str, tuple], object] = {
        ("AdminUtils", "HashedAccountsEnabled", ()): True,
        ("HashedAccounts", "HashedAccountRegistrationDeposit", ()): 100,
        ("HashedAccounts", "StatelessPqAuthorities", (stateless_parent.ss58_address,)): {"algo": 1},
        ("System", "Account", (stateless_parent.ss58_address,)): {
            "data": {"free": 600, "frozen": 200}
        },
    }

    async def _fake_query(module, storage_function, params=None, block_hash=None):
        return storage.get((module, storage_function, tuple(params or ())))

    sub.query = AsyncMock(side_effect=_fake_query)

    class _Codec:
        def constant(self, module, name):
            if (module, name) == ("Balances", "ExistentialDeposit"):
                return 500
            return None

    codec = _Codec()
    assert not await sub._requires_pq_derived_protection(stateless_parent.ss58_address, block_hash)
    assert await sub._is_known_pq_parent(stateless_parent.ss58_address, block_hash)

    # free=600, frozen=200, ED=500 -> max(frozen, ED) = 500 -> deposit 100 fits, deposit 101 fails!
    assert await sub._can_reserve_registration_deposit(
        stateless_parent.ss58_address, block_hash, codec
    )
    storage[("HashedAccounts", "HashedAccountRegistrationDeposit", ())] = 101
    assert not await sub._can_reserve_registration_deposit(
        stateless_parent.ss58_address, block_hash, codec
    )


@pytest.mark.asyncio
async def test_sdk_m4_proxy_mevshield_and_m5_first_use_rotating_pq_as_derivative():
    """SDK Sudo classifier matches runtime M4 (no proxy-wrapped MevShield) and
    M5 (first-use rotating PQ outer signer rejected on legacy Utility.as_derivative)."""
    from bittensor._transport.interface import SubstrateConnection

    sub = SubstrateConnection.__new__(SubstrateConnection)
    block_hash = "0x" + "55" * 32
    sudo_kp = Keypair.create_from_seed(bytes([60]) * 32)
    any_proxy = Keypair.create_from_seed(bytes([61]) * 32)
    rot_pq = Keypair.create_from_seed(off_curve_seed(62, CRYPTO_MLDSA65), CRYPTO_MLDSA65)

    storage: dict[tuple[str, str, tuple], object] = {
        ("Sudo", "Key", ()): sudo_kp.ss58_address,
        ("Proxy", "Proxies", (sudo_kp.ss58_address,)): (
            [{"delegate": any_proxy.ss58_address, "proxy_type": "Any", "delay": 0}],
            0,
        ),
    }

    async def _fake_query(module, storage_function, params=None, block_hash=None):
        return storage.get((module, storage_function, tuple(params or ())))

    sub.query = AsyncMock(side_effect=_fake_query)

    class _Codec:
        def decode_call(self, raw):
            return raw

    shield_leaf = {
        "call_module": "MevShield",
        "call_function": "submit_encrypted",
        "call_args": [{"name": "ciphertext", "value": b"\x00"}],
    }
    proxy_shield = {
        "call_module": "Proxy",
        "call_function": "proxy",
        "call_args": [
            {"name": "real", "value": {"Id": sudo_kp.ss58_address}},
            {"name": "force_proxy_type", "value": None},
            {"name": "call", "value": shield_leaf},
        ],
    }
    # M4: direct Any proxy -> Full; Proxy::proxy(MevShield) -> None.
    assert (
        await sub._sudo_override_mode_at(
            any_proxy.ss58_address, block_hash, call=shield_leaf, codec=_Codec()
        )
        == "full"
    )
    assert (
        await sub._sudo_override_mode_at(
            any_proxy.ss58_address, block_hash, call=proxy_shield, codec=_Codec()
        )
        == "none"
    )

    # M5: first-use rotating PQ outer signer rejected on Utility.as_derivative even when
    # unregistered (before MlDsaAccounts exists).
    deriv_sudo = sub._derivative_ss58(rot_pq.ss58_address, 0, safe=False)
    storage[("Sudo", "Key", ())] = deriv_sudo
    sudo_leaf = {"call_module": "Sudo", "call_function": "sudo", "call_args": []}
    as_deriv = {
        "call_module": "Utility",
        "call_function": "as_derivative",
        "call_args": [{"name": "index", "value": 0}, {"name": "call", "value": sudo_leaf}],
    }
    assert (
        await sub._sudo_override_mode_at(
            rot_pq.ss58_address,
            block_hash,
            call=as_deriv,
            codec=_Codec(),
            pq_outer_signer=True,
            rotating_pq_outer_signer=True,
        )
        == "none"
    )
