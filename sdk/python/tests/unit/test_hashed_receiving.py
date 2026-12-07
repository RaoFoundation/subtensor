"""Receiving-address boundaries using real native keys and the SDK call harness.

The fake substrate records calls; FRAME tests separately prove atomic dispatch.
These tests exercise information preservation and rejection before signing.
"""

from unittest.mock import AsyncMock

import pytest

from bittensor import Balance, Client, Policy, PolicyError
from bittensor.executor import Executor, _compose_intent_call
from bittensor.hashed import (
    descriptor_value,
    registration_descriptor_value,
    with_recipient_registration,
)
from bittensor.intents import Batch, Transfer, TransferAll
from bittensor.intents.coldkey import AnnounceColdkeySwap, SwapColdkeyAnnounced
from bittensor.intents.evm import FundEvmKey
from bittensor.intents.multisig import (
    MultisigApprove,
    MultisigCancel,
    MultisigExecute,
    MultisigIntentAdapter,
    MultisigThreshold1,
)
from bittensor.intents.registration import BurnedRegister, PowRegister, RegisterSubnet
from bittensor.intents.staking import MoveSwapStake, RemoveStake
from bittensor.receiving import Recipient, parse_recipient, receiving_address
from bittensor.result import BittensorError
from bittensor.sp_core import CRYPTO_HASHED, Keypair
from bittensor.wallet import Wallet
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.receiving import descriptor_receiving_address, off_curve_seed, on_curve_seed
from tests.harness.samples import ALICE, BOB, dev_wallet

GENESIS = bytes(32)
RESERVE = 200_000_000


@pytest.mark.parametrize("crypto_type", [4, 6, 7])
def test_tao_receiving_address_preserves_rotating_identity(crypto_type):
    key = Keypair.create_from_seed(bytes([91]) * 32, crypto_type)
    address = receiving_address(key)
    assert address.startswith("tao_")
    recipient = parse_recipient(address)
    assert recipient.account == key.ss58_address
    assert recipient.descriptor == bytes(key.hashed_descriptor)
    public = Keypair.from_hashed_descriptor(recipient.descriptor)
    assert public.crypto_type == crypto_type
    assert receiving_address(public) == address
    assert receiving_address(key.at_generation(17)) == address


async def test_registration_rejects_missing_descriptor_before_chain_access():
    chain = AsyncMock()
    with pytest.raises(ValueError, match="requires a descriptor"):
        await with_recipient_registration(
            chain,
            dev_wallet(),
            Transfer(BOB, 1),
            object(),
            recipients={"dest_ss58": Recipient(BOB, BOB)},
        )
    assert not chain.mock_calls


@pytest.fixture
def setup():
    chain = FakeSubstrate()
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], True)
    chain.seed_constant("HashedAccounts", "RegistrationDeposit", RESERVE)
    chain.seed("System", "Account", [ALICE], {"data": {"free": 10**12, "frozen": 0}})
    key = Keypair.create_from_seed(on_curve_seed(91, CRYPTO_HASHED), CRYPTO_HASHED)
    return chain, dev_wallet(), key, receiving_address(key)


def registered(chain, key, generation=17):
    chain.seed(
        "HashedAccounts",
        "Accounts",
        [key.ss58_address],
        {
            "descriptor": descriptor_value(bytes(key.hashed_descriptor)),
            "generation": generation,
            "commitment": key.at_generation(generation).hashed_current_commitment,
        },
    )


def pinned(semantic):
    return MultisigIntentAdapter(
        dispatch=MultisigThreshold1(other_signatories=[BOB], call=semantic.to_dict()),
        semantic=semantic,
        inner_call_data="0x0000",
    )


@pytest.mark.parametrize("threshold", [1, 2])
@pytest.mark.parametrize(
    "exists,enabled", [(False, True), (True, True), (False, False), (True, False)]
)
@pytest.mark.parametrize("companion", ["coldkey", "hotkey"])
async def test_multisig_discovers_local_ss58_recipient(
    setup, tmp_path, monkeypatch, threshold, exists, enabled, companion
):
    chain, _, key, _ = setup
    wallet = Wallet("sender", path=str(tmp_path))
    wallet.coldkeypub_file.set_keypair(Keypair(ss58_address=ALICE), encrypt=False)
    recipient = Wallet("recipient", path=str(tmp_path))
    public_file = recipient.coldkeypub_file if companion == "coldkey" else recipient.hotkeypub_file
    public_file.set_keypair(key.public_only(), encrypt=False)
    monkeypatch.setattr(
        Wallet, "coldkey", property(lambda _: pytest.fail("must not open private keys"))
    )
    monkeypatch.setattr(
        Wallet, "hotkey", property(lambda _: pytest.fail("must not open private keys"))
    )
    if exists:
        registered(chain, key)
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], enabled)
    transfer = Transfer(key.ss58_address, 1)
    kwargs = {"other_signatories": [BOB], "call": transfer.to_dict()}
    intent = (
        MultisigThreshold1(**kwargs) if threshold == 1 else MultisigExecute(threshold=2, **kwargs)
    )
    if not enabled:
        for operation in (transfer, intent):
            with pytest.raises(ValueError, match="not enabled"):
                await _compose_intent_call(chain, operation, wallet)
    elif not exists:
        direct, _ = await _compose_intent_call(chain, transfer, wallet)
        assert direct.params["calls"][0].function == "register"
        with pytest.raises(ValueError, match="direct sponsor"):
            await _compose_intent_call(chain, intent, wallet)
    else:
        origin = chain.multisig_account([ALICE, BOB], threshold).ss58_address
        build_transfer = Transfer.build

        async def check_origin(transfer, substrate, view):
            assert view.ss58_address == origin
            return await build_transfer(transfer, substrate, view)

        monkeypatch.setattr(Transfer, "build", check_origin)
        call, _ = await _compose_intent_call(chain, intent, wallet)
        guarded = call.params["call"]
        assert (guarded.module, guarded.function) == ("Utility", "batch_all")
        check, payment = guarded.params["calls"]
        assert (check.module, check.function) == ("HashedAccounts", "check_registered")
        assert check.params["descriptor"] == registration_descriptor_value(
            bytes(key.hashed_descriptor)
        )
        assert payment.params == {"dest": key.ss58_address, "value": 10**9}
    assert not chain.submissions


@pytest.mark.parametrize("scheme", [4, 6])
@pytest.mark.parametrize("companion", ["coldkey", "hotkey"])
@pytest.mark.parametrize(
    "exists,enabled", [(False, True), (True, True), (False, False), (True, False)]
)
async def test_proxied_batch_discovers_local_ss58_recipient(
    setup, tmp_path, monkeypatch, scheme, companion, exists, enabled
):
    chain, _, _, _ = setup
    key = Keypair.create_from_seed(on_curve_seed(91, scheme), scheme)
    wallet = Wallet("sender", path=str(tmp_path))
    wallet.coldkeypub_file.set_keypair(Keypair(ss58_address=ALICE), encrypt=False)
    recipient = Wallet("recipient", path=str(tmp_path))
    public_file = recipient.coldkeypub_file if companion == "coldkey" else recipient.hotkeypub_file
    public_file.set_keypair(key.public_only(), encrypt=False)
    monkeypatch.setattr(
        Wallet, "coldkey", property(lambda _: pytest.fail("must not open private keys"))
    )
    monkeypatch.setattr(
        Wallet, "hotkey", property(lambda _: pytest.fail("must not open private keys"))
    )
    if exists:
        registered(chain, key)
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], enabled)
    build_transfer = Transfer.build

    async def check_origin(transfer, substrate, view):
        assert view.ss58_address == BOB
        return await build_transfer(transfer, substrate, view)

    monkeypatch.setattr(Transfer, "build", check_origin)
    intent = Batch([Transfer(key.ss58_address, 1)])
    if not enabled or not exists:
        error = "not enabled" if not enabled else "direct transfer"
        with pytest.raises(ValueError, match=error):
            await _compose_intent_call(chain, intent, wallet, proxy_for=BOB)
    else:
        call, extras = await _compose_intent_call(chain, intent, wallet, proxy_for=BOB)
        assert (call.module, call.function) == ("Proxy", "proxy")
        assert call.params["real"] == BOB
        batch = call.params["call"]
        assert (batch.module, batch.function) == ("Utility", "batch_all")
        guard, payment = batch.params["calls"]
        assert (guard.module, guard.function) == ("HashedAccounts", "check_registered")
        assert guard.params["descriptor"] == registration_descriptor_value(
            bytes(key.hashed_descriptor)
        )
        assert payment.params == {"dest": key.ss58_address, "value": 10**9}
        assert extras["hashed_registration_guards"] == [key.ss58_address]
    assert not chain.submissions


@pytest.mark.parametrize("nested", [False, True])
async def test_local_ss58_multisig_approval_bytes_keep_recipient_guard(setup, tmp_path, nested):
    chain, _, key, _ = setup
    wallet = Wallet("sender", path=str(tmp_path))
    wallet.coldkeypub_file.set_keypair(Keypair(ss58_address=ALICE), encrypt=False)
    Wallet("recipient", path=str(tmp_path)).coldkeypub_file.set_keypair(
        key.public_only(), encrypt=False
    )
    registered(chain, key)
    semantic = Transfer(key.ss58_address, 1)
    if nested:
        semantic = MultisigThreshold1(other_signatories=[BOB], call=semantic.to_dict())
    kwargs = {"threshold": 2, "other_signatories": [BOB], "call": semantic.to_dict()}
    opening, _ = await _compose_intent_call(chain, MultisigApprove(**kwargs), wallet)
    inner = opening.params["call"]
    guarded = inner.params["call"] if nested else inner
    assert guarded.function == "batch_all"
    assert guarded.params["calls"][0].function == "check_registered"

    # Subsequent approval, execution, and cancellation must use the same guarded bytes.
    timepoint = {"height": 1, "index": 0}
    for intent in (
        MultisigApprove(**kwargs, timepoint=timepoint),
        MultisigCancel(**kwargs, timepoint=timepoint),
    ):
        call, _ = await _compose_intent_call(chain, intent, wallet)
        assert call.params["call_hash"] == inner.call_hash
    adapter = MultisigIntentAdapter(
        dispatch=MultisigExecute(**kwargs, timepoint=timepoint),
        semantic=semantic,
        inner_call_data="0x" + inner.data.hex(),
    )
    call, _ = await _compose_intent_call(chain, adapter, wallet)
    assert call.params["call"].data == inner.data

    # An imported unguarded call must still be rejected before the wrapper can use it.
    adapter.inner_call_data = "0x" + guarded.params["calls"][-1].data.hex()
    with pytest.raises(ValueError, match="imported multisig"):
        await _compose_intent_call(chain, adapter, wallet)
    assert not chain.submissions


@pytest.mark.parametrize("threshold", [1, 2])
@pytest.mark.parametrize("batched", [False, True])
async def test_direct_multisig_nested_receiving_payment_keeps_guards(
    setup, threshold, batched, monkeypatch
):
    chain, wallet, key, address = setup
    registered(chain, key)
    origin = chain.multisig_account([ALICE, BOB], threshold).ss58_address
    build_transfer = Transfer.build

    async def check_origin(transfer, substrate, view):
        assert view.ss58_address == origin
        return await build_transfer(transfer, substrate, view)

    monkeypatch.setattr(Transfer, "build", check_origin)
    inner = Transfer(address, 1)
    if batched:
        inner = Batch([inner])
    kwargs = {"other_signatories": [BOB], "call": inner.to_dict()}
    intent = (
        MultisigThreshold1(**kwargs) if threshold == 1 else MultisigExecute(threshold=2, **kwargs)
    )
    call, _ = await _compose_intent_call(chain, intent, wallet)
    assert call.module == "Multisig"
    guarded = call.params["call"]
    assert (guarded.module, guarded.function) == ("Utility", "batch_all")
    check, payment = guarded.params["calls"]
    assert (check.module, check.function) == ("HashedAccounts", "check_registered")
    assert check.params["descriptor"] == registration_descriptor_value(bytes(key.hashed_descriptor))
    assert payment.params == {"dest": key.ss58_address, "value": 10**9}


@pytest.mark.parametrize("threshold", [1, 2])
async def test_direct_multisig_rejects_unregistered_receiving_recipient(setup, threshold):
    chain, wallet, _, address = setup
    kwargs = {"other_signatories": [BOB], "call": Transfer(address, 1).to_dict()}
    intent = (
        MultisigThreshold1(**kwargs) if threshold == 1 else MultisigExecute(threshold=2, **kwargs)
    )
    with pytest.raises(ValueError, match="direct sponsor"):
        await _compose_intent_call(chain, intent, wallet)
    assert not chain.submissions


@pytest.mark.parametrize("threshold", [1, 2])
async def test_pinned_bytes_cannot_hide_receiving_inputs_inside_multisig(setup, threshold):
    chain, wallet, key, address = setup
    registered(chain, key)
    # The enclosing threshold-one group must afford its nested opening
    # approval so the test reaches the imported-byte/recipient guard.
    origin = chain.multisig_account([ALICE, BOB], 1).ss58_address
    chain.seed("System", "Account", [origin], {"data": {"free": 10**9}})
    kwargs = {"other_signatories": [BOB], "call": Transfer(address, 1).to_dict()}
    semantic = (
        MultisigThreshold1(**kwargs) if threshold == 1 else MultisigExecute(threshold=2, **kwargs)
    )
    adapter = pinned(semantic)
    adapter.wrap_call = AsyncMock()
    with pytest.raises(ValueError, match="imported multisig"):
        await _compose_intent_call(chain, adapter, wallet)
    adapter.wrap_call.assert_not_awaited()


def test_address_preserves_original_descriptor_after_rotation(setup):
    _, _, key, address = setup
    recipient = parse_recipient(address)
    assert len(address) == 60
    assert recipient.account == key.ss58_address
    assert recipient.descriptor == bytes(key.hashed_descriptor)
    assert receiving_address(key) == address
    assert receiving_address(key.at_generation(123)) == address


async def test_remote_payment_keeps_complete_input_and_registers_before_funding(setup):
    chain, wallet, key, address = setup
    intent = Transfer(address, 1)
    plan = await Executor(chain).plan(intent, wallet)
    assert not plan.violations
    assert intent.dest_ss58 == address
    assert plan.args["dest_ss58"] == address
    assert plan.call.function == "batch_all"
    guard, payment = plan.call.params["calls"]
    assert guard.params["descriptor"] == registration_descriptor_value(bytes(key.hashed_descriptor))
    assert payment.params["dest"] == key.ss58_address
    assert payment.params["value"] == 10**9
    assert plan.spend.rao == 10**9 + RESERVE
    result = await Executor(chain).execute(
        intent, wallet, max_registration_deposit=Balance.from_rao(RESERVE)
    )
    assert result.success
    assert chain.last_call == plan.call


async def test_remote_wallet_object_uses_only_its_public_file(tmp_path, setup, monkeypatch):
    chain, wallet, _, _ = setup
    remote = Wallet("remote", path=str(tmp_path / "another-machine"))
    remote.regenerate_coldkey(
        seed=bytes([92]) * 32, crypto_type=CRYPTO_HASHED, use_password=False, suppress=True
    )
    monkeypatch.setattr(
        Wallet,
        "coldkey",
        property(lambda _: pytest.fail("recipient private key must not be accessed")),
    )
    plan = await Executor(chain).plan(Transfer(remote, 1), wallet)
    assert plan.extras["hashed_registration"] == remote.coldkeypub.ss58_address
    assert plan.args["dest_ss58"].startswith("tao_")


@pytest.mark.parametrize(
    "case", ["checksum", "version", "legacy_version", "whitespace", "disabled"]
)
async def test_bad_receiving_addresses_fail_before_composition_or_submission(setup, case):
    chain, wallet, _key, address = setup
    chain.compose = AsyncMock(wraps=chain.compose)
    if case == "checksum":
        address = address[:-2] + ("A" if address[-2] != "A" else "B") + address[-1]
    elif case == "version":
        address = "bth1_" + address.removeprefix("tao_")
    elif case == "legacy_version":
        address = "bth2_" + address.removeprefix("tao_")
    elif case == "whitespace":
        address = " " + address
    else:
        chain.seed("AdminUtils", "HashedAccountsEnabled", [], False)
    with pytest.raises(ValueError):
        await Executor(chain).execute(Transfer(address, 1), wallet)
    chain.compose.assert_not_awaited()
    assert not chain.submissions


@pytest.mark.parametrize("exists", [False, True])
async def test_policy_counts_maximum_registration_reserve_before_signing(setup, exists):
    chain, wallet, key, address = setup
    if exists:
        registered(chain, key)
    policy = Policy(max_spend_tao="1.1")
    plan = await Executor(chain).plan(Transfer(address, 1), wallet, policy=policy)
    assert any("max_spend" in item for item in plan.violations) == (not exists)
    assert plan.extras["hashed_registration_max_deposit_rao"] == (0 if exists else RESERVE)
    assert ("hashed_registration" not in plan.extras) == exists
    assert plan.call.params["calls"][0].function == ("check_registered" if exists else "register")
    if exists:
        assert (await Executor(chain).execute(Transfer(address, 1), wallet, policy=policy)).success
    else:
        with pytest.raises(PolicyError):
            await Executor(chain).execute(Transfer(address, 1), wallet, policy=policy)
        assert not chain.submissions


@pytest.mark.parametrize("keep_alive", [False, True])
async def test_first_payment_requires_fee_reserve_and_existential_deposit(setup, keep_alive):
    chain, wallet, _, address = setup
    required = 10**9 + RESERVE + chain.fee.rao + 500
    intent = Transfer(address, 1, keep_alive=keep_alive)
    for delta, blocked in [(-1, True), (0, False)]:
        chain.seed("System", "Account", [ALICE], {"data": {"free": required + delta}})
        preview = await Executor(chain).preflight(intent, wallet)
        assert preview.required_free.rao == required
        assert bool(preview.blocks) == blocked
    chain.estimate_fee = AsyncMock(side_effect=RuntimeError("offline"))
    with pytest.raises(PolicyError, match="could not quote"):
        await Executor(chain).execute(intent, wallet)
    assert not chain.submissions


async def test_send_all_stays_a_runtime_sweep_after_reserving_setup(setup):
    chain, wallet, _, address = setup
    plan = await Executor(chain).plan(TransferAll(address, keep_alive=False), wallet)
    guard, sweep = plan.call.params["calls"]
    assert guard.function == "register"
    assert sweep.function == "transfer_all"
    assert sweep.params["keep_alive"] is False
    assert "value" not in sweep.params


@pytest.mark.parametrize("form", ["typed", "explicit", "local"])
async def test_first_setup_inside_batch_is_rejected_for_every_recipient_form(
    setup, monkeypatch, form
):
    chain, wallet, key, address = setup
    if form == "typed":
        transfer = Transfer(address, 1)
    else:
        transfer = Transfer(key.ss58_address, 1)
        if form == "explicit":
            transfer.hashed_descriptor = bytes(key.hashed_descriptor).hex()
        else:
            monkeypatch.setattr(
                "bittensor.hashed._local_descriptor", lambda *_: bytes(key.hashed_descriptor)
            )
    with pytest.raises(ValueError, match="first payment"):
        await Executor(chain).execute(Batch([transfer]), wallet)
    assert not chain.submissions


async def test_registered_batch_flattens_guards_and_deduplicates_reserve(setup):
    chain, wallet, key, address = setup
    registered(chain, key)
    plan = await Executor(chain).plan(Batch([Transfer(address, 1), Transfer(address, 2)]), wallet)
    assert [call.function for call in plan.call.params["calls"]] == [
        "check_registered",
        "transfer_keep_alive",
        "check_registered",
        "transfer_keep_alive",
    ]
    assert plan.extras["hashed_registration_max_deposit_rao"] == 0
    assert plan.spend.rao == 3 * 10**9
    # A reorg makes the check fail; it cannot reserve funds or initialize an account.
    one = await Executor(chain).plan(
        Batch([Transfer(address, 1)]), wallet, policy=Policy(max_spend_tao="1.1")
    )
    assert not one.violations


@pytest.mark.parametrize("intent_type", [SwapColdkeyAnnounced, AnnounceColdkeySwap])
@pytest.mark.parametrize("form", ["typed", "local"])
async def test_coldkey_swap_uses_finalized_registration_without_a_batch(
    setup, monkeypatch, form, intent_type
):
    chain, wallet, key, address = setup
    registered(chain, key)
    if form == "local":
        address = key.ss58_address
        monkeypatch.setattr(
            "bittensor.hashed._local_descriptor", lambda *_: bytes(key.hashed_descriptor)
        )
    chain.query = AsyncMock(wraps=chain.query)
    finalized_hash = await chain.block_hash(await chain.finalized_block_number())
    intent = intent_type(address)
    plan = await Executor(chain).plan(intent, wallet)
    assert plan.call.module == "SubtensorModule"
    assert plan.call.function == (
        "announce_coldkey_swap_v2"
        if intent_type is AnnounceColdkeySwap
        else "swap_coldkey_announced"
    )
    assert plan.call == await intent_type(key.ss58_address).build(chain, wallet)
    assert plan.extras["hashed_registration_finalized_at"] == finalized_hash
    assert "hashed_registration_guards" not in plan.extras
    assert "hashed_registration_max_deposit_rao" not in plan.extras
    chain.query.assert_any_await(
        "HashedAccounts", "Accounts", [key.ss58_address], block_hash=finalized_hash
    )
    assert (await Executor(chain).execute(intent, wallet)).success
    assert chain.last_call == plan.call


@pytest.mark.parametrize("intent_type", [SwapColdkeyAnnounced, AnnounceColdkeySwap])
@pytest.mark.parametrize("finalized_state", ["missing", "mismatch", "unavailable"])
async def test_coldkey_swap_rejects_unverified_finalized_destination(
    setup, finalized_state, intent_type
):
    chain, wallet, key, address = setup
    # A matching best-head registration is insufficient: it may be reorged out.
    registered(chain, key)
    query = chain.query
    finalized_hash = await chain.block_hash(await chain.finalized_block_number())

    async def query_at(module, storage_function, params=None, block_hash=None):
        if (module, storage_function) == ("HashedAccounts", "Accounts"):
            if block_hash is None:
                return await query(module, storage_function, params, block_hash)
            assert block_hash == finalized_hash
            if finalized_state == "unavailable":
                raise RuntimeError("finalized state unavailable")
            if finalized_state == "missing":
                return None
            other = Keypair.create_from_seed(bytes([92]) * 32, CRYPTO_HASHED)
            return {"descriptor": descriptor_value(bytes(other.hashed_descriptor))}
        return await query(module, storage_function, params, block_hash)

    chain.query = AsyncMock(side_effect=query_at)
    error, message = {
        "missing": (ValueError, "registration is not finalized"),
        "mismatch": (ValueError, "descriptor does not match"),
        "unavailable": (RuntimeError, "finalized state unavailable"),
    }[finalized_state]
    with pytest.raises(error, match=message):
        await Executor(chain).execute(intent_type(address), wallet)
    assert not chain.submissions


@pytest.mark.parametrize("intent_type", [SwapColdkeyAnnounced, AnnounceColdkeySwap])
async def test_coldkey_swap_missing_finalized_hash_cannot_fall_back_to_head(setup, intent_type):
    chain, wallet, key, address = setup
    registered(chain, key)
    block_hash = chain.block_hash

    async def missing_finalized_hash(block=None):
        return await block_hash(block) if block == 0 else None

    chain.block_hash = AsyncMock(side_effect=missing_finalized_hash)
    with pytest.raises(ValueError, match="could not verify finalized"):
        await Executor(chain).execute(intent_type(address), wallet)
    assert not chain.submissions


@pytest.mark.parametrize("intent_type", [SwapColdkeyAnnounced, AnnounceColdkeySwap])
async def test_hashed_coldkey_swap_cannot_be_rewrapped_in_a_batch(setup, intent_type):
    chain, wallet, key, address = setup
    registered(chain, key)
    with pytest.raises(ValueError, match="submit the coldkey swap directly"):
        await Executor(chain).execute(Batch([intent_type(address)]), wallet)
    assert not chain.submissions


async def test_first_coldkey_announcement_keeps_atomic_registration_setup(setup):
    chain, wallet, key, address = setup
    plan = await Executor(chain).plan(AnnounceColdkeySwap(address), wallet)
    guard, announcement = plan.call.params["calls"]
    assert guard.function == "register"
    assert announcement.function == "announce_coldkey_swap_v2"
    assert announcement.params == {"new_coldkey": key.ss58_address}


async def test_classical_coldkey_swap_does_not_require_hashed_registration(setup):
    chain, wallet, _, _ = setup
    chain.finalized_block_number = AsyncMock(side_effect=AssertionError("unexpected lookup"))
    plan = await Executor(chain).plan(SwapColdkeyAnnounced(BOB), wallet)
    assert plan.call.function == "swap_coldkey_announced"
    assert plan.call.params == {"new_coldkey": BOB}


@pytest.mark.parametrize("operation", ["move_swap", "claim_unstake"])
@pytest.mark.parametrize("batched", [False, True])
async def test_registered_composite_operation_has_one_atomic_batch(setup, operation, batched):
    chain, wallet, key, address = setup
    registered(chain, key)
    if operation == "move_swap":
        intent = MoveSwapStake(BOB, 1, address, 2, 1, slippage_protection=False)
        expected = ["check_registered", "move_stake", "swap_stake"]
    else:
        intent = RemoveStake(address, 0, 1, slippage_protection=False, claim=True)
        expected = ["check_registered", "claim_root_with_hotkey", "remove_stake"]
    if batched:
        intent = Batch([intent])
    call, _ = await _compose_intent_call(chain, intent, wallet)
    assert call.function == "batch_all"
    assert [child.function for child in call.params["calls"]] == expected


async def test_atomic_flattening_round_trips_real_scale_calls():
    from bittensor._generated import calls
    from bittensor.hashed import atomic_calls
    from tests.conftest import golden_codec

    codec = golden_codec()
    chain = FakeSubstrate()
    chain.decode_scale = AsyncMock(side_effect=codec.decode)
    chain.compose = AsyncMock(side_effect=lambda call: codec.compose_call(*call))
    leaf = codec.compose_call(*calls.Balances.transfer_keep_alive(dest=BOB, value=123))
    nested = codec.compose_call(*calls.Utility.batch_all(calls=[leaf, leaf]))
    outer = codec.compose_call(*calls.Utility.batch_all(calls=[nested, leaf]))
    flat = await atomic_calls(chain, outer)
    recomposed = codec.compose_call(*calls.Utility.batch_all(calls=flat))
    assert recomposed.data == codec.compose_call(*calls.Utility.batch_all(calls=[leaf] * 3)).data
    # Flattening must retain a child's proxy origin and its encoded nested call.
    proxied = codec.compose_call(*calls.Proxy.proxy(real=ALICE, force_proxy_type=None, call=leaf))
    wrapped = codec.compose_call(*calls.Utility.batch_all(calls=[proxied]))
    flattened = await atomic_calls(chain, wrapped)
    assert codec.compose_call(*calls.Utility.batch_all(calls=flattened)).data == wrapped.data
    for wrapper in ["batch", "force_batch"]:
        non_atomic = codec.compose_call("Utility", wrapper, {"calls": [leaf]})
        assert await atomic_calls(chain, non_atomic) == [non_atomic]


@pytest.mark.parametrize("form", ["typed", "explicit", "default_hotkey", "evm", "evm_disabled"])
@pytest.mark.parametrize("in_batch", [False, True])
async def test_imported_multisig_bytes_cannot_bypass_recipient_information(setup, form, in_batch):
    chain, wallet, key, address = setup
    registered(chain, key)
    if form == "typed":
        semantic = Transfer(address, 1)
    elif form == "explicit":
        semantic = Transfer(
            key.ss58_address, 1, hashed_descriptor=bytes(key.hashed_descriptor).hex()
        )
    elif form == "default_hotkey":
        wallet.hotkey = key
        semantic = BurnedRegister(netuid=1)
    else:
        semantic = FundEvmKey("0x" + "12" * 20, 1)
        if form == "evm_disabled":
            chain.seed("AdminUtils", "HashedAccountsEnabled", [], False)
            registered(chain, key)
            alias = "0x" + bytes(key.public_key)[:20].hex()
            chain.seed("HashedAccounts", "EvmAliases", [alias], key.ss58_address)
            semantic = FundEvmKey(alias, 1)
    if in_batch:
        semantic = Batch([semantic])
    adapter = pinned(semantic)
    adapter.wrap_call = AsyncMock()
    # An unavailable semantic route may fail earlier during reconstruction;
    # neither that nor mismatched bytes may reach the pinned-call wrapper.
    with pytest.raises((ValueError, BittensorError)):
        await _compose_intent_call(chain, adapter, wallet)
    adapter.wrap_call.assert_not_awaited()
    assert not chain.submissions


@pytest.mark.parametrize("tamper", [None, "amount", "destination", "remove_guard"])
async def test_pinned_receiving_payment_requires_exact_guarded_call(setup, tamper):
    chain, wallet, key, address = setup
    registered(chain, key)
    semantic = Transfer(address, 1)
    original, _ = await _compose_intent_call(chain, semantic, wallet)
    adapter = pinned(semantic)
    adapter.inner_call_data = "0x" + original.data.hex()
    if tamper == "amount":
        adapter.semantic = Transfer(address, 2)
    elif tamper == "destination":
        other = Keypair.create_from_seed(bytes([92]) * 32, CRYPTO_HASHED)
        registered(chain, other)
        adapter.semantic = Transfer(receiving_address(other), 1)
    elif tamper == "remove_guard":
        adapter.inner_call_data = "0x" + original.params["calls"][-1].data.hex()
    adapter.wrap_call = AsyncMock(side_effect=lambda substrate, wallet, call: call)
    if tamper:
        with pytest.raises(ValueError, match="do not match the verified recipient"):
            await _compose_intent_call(chain, adapter, wallet)
        adapter.wrap_call.assert_not_awaited()
    else:
        actual, extras = await _compose_intent_call(chain, adapter, wallet)
        assert actual.data == original.data
        assert extras["hashed_registration_guards"] == [key.ss58_address]
        adapter.wrap_call.assert_awaited_once()


async def test_default_in_memory_hashed_hotkey_retains_setup_descriptor(setup):
    chain, wallet, key, _ = setup
    wallet.hotkey = key
    call, extras = await _compose_intent_call(chain, BurnedRegister(netuid=1), wallet)
    assert extras["hashed_registration"] == key.ss58_address
    guard, registration = call.params["calls"]
    assert guard.params["descriptor"] == registration_descriptor_value(bytes(key.hashed_descriptor))
    assert registration.params["hotkey"] == key.ss58_address


async def test_pow_keeps_direct_fee_free_call_after_finalized_registration(setup):
    chain, wallet, key, _ = setup
    wallet.hotkey = key
    registered(chain, key)
    chain.query = AsyncMock(wraps=chain.query)
    intent = PowRegister(netuid=1, work_block=1, nonce=0, work_hex="00" * 32)
    call, extras = await _compose_intent_call(chain, intent, wallet)
    assert (call.module, call.function) == ("SubtensorModule", "pow_register")
    assert extras["hashed_registration_finalized_at"]
    registry_reads = [
        c for c in chain.query.call_args_list if c.args[:2] == ("HashedAccounts", "Accounts")
    ]
    assert registry_reads
    assert all(
        c.kwargs["block_hash"] == extras["hashed_registration_finalized_at"] for c in registry_reads
    )


async def test_pow_requires_sponsored_registration_before_mining_submission(setup):
    chain, wallet, key, _ = setup
    wallet.hotkey = key
    intent = PowRegister(netuid=1, work_block=1, nonce=0, work_hex="00" * 32)
    with pytest.raises(ValueError, match=r"register.*finaliz"):
        await _compose_intent_call(chain, intent, wallet)


async def test_registry_descriptor_mismatch_is_rejected(setup):
    chain, wallet, key, address = setup
    other = Keypair.create_from_seed(bytes([93]) * 32, CRYPTO_HASHED)
    chain.seed(
        "HashedAccounts",
        "Accounts",
        [key.ss58_address],
        {"descriptor": descriptor_value(bytes(other.hashed_descriptor))},
    )
    with pytest.raises(ValueError, match="registered hashed descriptor"):
        await Executor(chain).execute(Transfer(address, 1), wallet)
    assert not chain.submissions


async def test_reads_resolve_native_and_independently_encoded_addresses_on_client_and_snapshot(
    setup,
):
    chain, _, key, address = setup
    client = Client("local", substrate=chain)
    chain.seed("System", "Account", [key.ss58_address], {"data": {"free": 123456}})
    for view in (client, await client.at(50)):
        assert await view.read("balance", coldkey_ss58=address) == Balance.from_rao(123456)
        assert await view.read("balance", coldkey_ss58=descriptor_receiving_address(key)) == (
            Balance.from_rao(123456)
        )


@pytest.mark.parametrize("code", [4, 6])
@pytest.mark.parametrize("independent", [False, True])
async def test_cli_wallet_aggregations_resolve_receiving_addresses(code, independent):
    from bittensor.cli.helpers import wallet_balance_row, wallet_balance_rows, wallet_inspect_data

    chain = FakeSubstrate()
    key = Keypair.create_from_seed(bytes([91]) * 32, code)
    address = descriptor_receiving_address(key) if independent else receiving_address(key)
    chain.seed("System", "Account", [key.ss58_address], {"data": {"free": 123456}})
    runtime_call = chain.runtime_call

    async def checked_runtime(api, method, params=None, **kwargs):
        # The fake normally accepts any string; real SCALE encoding rejects receiving descriptors.
        assert "tao_" not in repr(params)
        return await runtime_call(api, method, params, **kwargs)

    chain.runtime_call = checked_runtime
    client = Client("local", substrate=chain)
    single = await wallet_balance_row(client, "test", address)
    many = await wallet_balance_rows(client, [("test", address)])
    inspected, _ = await wallet_inspect_data(client, "test", address)
    for row in (single, many[0], inspected["balance"]):
        assert row["coldkey"] == address
        assert row["free"].rao == 123456


@pytest.mark.parametrize("code", [4, 6])
async def test_cli_registrations_match_local_descriptors_to_chain_accounts(code):
    from bittensor.cli.helpers import wallet_registration_rows

    chain = FakeSubstrate()
    key = Keypair.create_from_seed(bytes([92]) * 32, code)
    address = descriptor_receiving_address(key)
    chain.seed("SubtensorModule", "OwnedHotkeys", [ALICE], [key.ss58_address])
    chain.seed("SubtensorModule", "Uids", [1, key.ss58_address], 7)
    result = await wallet_registration_rows(
        Client("local", substrate=chain), [("test", ALICE, [("hot", address)])], netuid=1
    )
    assert result[0]["hotkeys"] == [
        {
            "name": "hot",
            "hotkey": address,
            "local": True,
            "registrations": [{"netuid": 1, "uid": 7}],
        }
    ]


@pytest.mark.parametrize("code", [4, 6])
async def test_cli_locked_balance_uses_account_for_query_and_response(code):
    from types import SimpleNamespace

    from bittensor.cli.helpers import _locked_value

    chain = FakeSubstrate()
    key = Keypair.create_from_seed(bytes([94]) * 32, code)

    def availability(params):
        assert params == [[key.ss58_address], [1]]
        return {key.ss58_address: {1: {"locked": 123456}}}

    chain.seed_runtime("StakeInfoRuntimeApi", "get_stake_availability_for_coldkeys", availability)
    valuation = SimpleNamespace(
        positions=[SimpleNamespace(netuid=1)], block=50, spot_value=lambda amount: amount
    )
    value, subnets = await _locked_value(
        Client("local", substrate=chain), receiving_address(key), valuation
    )
    assert value.rao == 123456
    assert subnets == 1


async def test_proxy_identity_is_normalized_without_losing_payment_guard(setup):
    chain, wallet, key, address = setup
    registered(chain, key)
    plan = await Executor(chain).plan(Transfer(address, 1), wallet, proxy_for=address)
    assert plan.call.function == "proxy"
    assert plan.call.params["real"] == key.ss58_address
    assert plan.call.params["call"].function == "batch_all"


async def test_subnet_completion_uses_resolved_proxy_owner_and_hotkey(setup, monkeypatch):
    chain, wallet, key, address = setup
    registered(chain, key)
    chain.seed("System", "Account", [key.ss58_address], {"data": {"free": 10**12}})
    completion = AsyncMock()
    monkeypatch.setattr("bittensor.executor._complete_subnet_registration", completion)
    await Executor(chain).execute(RegisterSubnet(hotkey_ss58=address), wallet, proxy_for=address)
    assert completion.await_count == 1
    assert completion.await_args.kwargs["owner"] == key.ss58_address
    assert completion.await_args.kwargs["hotkey"] == key.ss58_address


@pytest.mark.parametrize("wrapper", ["batch", "multisig"])
async def test_wrapped_preflight_queries_the_internal_account(setup, monkeypatch, wrapper):
    chain, _, key, address = setup
    registered(chain, key)
    semantic = BurnedRegister(netuid=1, hotkey_ss58=address)
    seen = []
    original = BurnedRegister.preflight

    async def checked(self, *args, **kwargs):
        seen.append(self.hotkey_ss58)
        return await original(self, *args, **kwargs)

    monkeypatch.setattr(BurnedRegister, "preflight", checked)
    wrapped = Batch([semantic]) if wrapper == "batch" else pinned(semantic)
    await wrapped.preflight(chain, ALICE, ALICE)
    assert seen == [key.ss58_address]


@pytest.mark.parametrize("code", [0, 1, 4, 6])
def test_all_wallet_addresses_are_network_independent(code):
    key = Keypair.create_from_seed(bytes([39]) * 32, code)
    assert parse_recipient(receiving_address(key)).account == key.ss58_address


@pytest.mark.parametrize("code", [4, 6])
@pytest.mark.parametrize("registered_here", [False, True])
async def test_descriptor_address_uses_registration_on_selected_chain(code, registered_here):
    chain = FakeSubstrate()
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], True)
    chain.seed_constant("HashedAccounts", "RegistrationDeposit", RESERVE)
    key = Keypair.create_from_seed(on_curve_seed(39, code), code)
    if registered_here:
        registered(chain, key)
    address = descriptor_receiving_address(key)
    assert address == receiving_address(key)
    assert parse_recipient(address).account == key.ss58_address
    plan = await Executor(chain).plan(Transfer(address, 1), dev_wallet())
    guard, transfer = plan.call.params["calls"]
    assert guard.function == ("check_registered" if registered_here else "register")
    assert guard.params["descriptor"] == registration_descriptor_value(bytes(key.hashed_descriptor))
    assert transfer.params["dest"] == key.ss58_address


async def test_live_admin_switch_is_not_cached_and_keeps_existing_evm_bindings():
    from bittensor.evm.addresses import resolve_evm_recipient
    from bittensor.hashed import hashed_accounts_enabled
    from bittensor.sp_core import ss58_decode

    chain = FakeSubstrate()
    chain.seed_constant("HashedAccounts", "RegistrationDeposit", 100)
    key = Keypair.create_from_seed(bytes([95]) * 32, 6)
    alias = "0x" + bytes(ss58_decode(key.ss58_address))[:20].hex()
    chain.seed("HashedAccounts", "EvmAliases", [alias], key.ss58_address)
    chain.seed(
        "HashedAccounts",
        "Accounts",
        [key.ss58_address],
        {
            "descriptor": descriptor_value(bytes(key.hashed_descriptor)),
            "generation": 0,
            "commitment": key.hashed_current_commitment,
        },
    )
    for enabled in (False, True, False, True):
        chain.seed("AdminUtils", "HashedAccountsEnabled", [], enabled)
        assert await hashed_accounts_enabled(chain) is enabled
        assert (await resolve_evm_recipient(chain, alias)).account == key.ss58_address


def _nested_recipient_intent(wrapper, transfer):
    from bittensor.intents.crowdloan import CreateCrowdloan
    from bittensor.intents.proxy import ExecuteProxyAnnounced

    spec = transfer.to_dict()
    if wrapper == "proxy":
        return ExecuteProxyAnnounced(
            delegate_ss58=ALICE, real_ss58=BOB, inner_op=spec.pop("op"), inner_args=spec
        )
    return CreateCrowdloan(1, 1, 10, 1000, call=spec)


@pytest.mark.parametrize("wrapper", ["proxy", "crowdloan"])
@pytest.mark.parametrize("typed", [False, True])
async def test_nested_recipient_keeps_guard_and_dispatch_origin(setup, monkeypatch, wrapper, typed):
    chain, wallet, key, address = setup
    registered(chain, key)
    transfer = Transfer(
        address if typed else key.ss58_address,
        1,
        hashed_descriptor=None if typed else bytes(key.hashed_descriptor),
    )
    build = Transfer.build

    async def check_origin(intent, substrate, view):
        assert view.ss58_address == (BOB if wrapper == "proxy" else ALICE)
        return await build(intent, substrate, view)

    monkeypatch.setattr(Transfer, "build", check_origin)
    outer, _ = await _compose_intent_call(
        chain, _nested_recipient_intent(wrapper, transfer), wallet
    )
    inner = outer.params["call"]
    assert (inner.module, inner.function) == ("Utility", "batch_all")
    guard, payment = inner.params["calls"]
    assert guard.function == "check_registered"
    assert guard.params["descriptor"] == registration_descriptor_value(bytes(key.hashed_descriptor))
    assert payment.params["dest"] == key.ss58_address


@pytest.mark.parametrize("wrapper", ["proxy", "crowdloan"])
async def test_nested_recipient_rejects_mismatched_descriptor(setup, wrapper):
    chain, wallet, key, _ = setup
    registered(chain, key)
    bad = Keypair.create_from_seed(bytes([92]) * 32, CRYPTO_HASHED)
    transfer = Transfer(key.ss58_address, 1, hashed_descriptor=bytes(bad.hashed_descriptor))
    with pytest.raises(ValueError, match="descriptor does not match"):
        await _compose_intent_call(chain, _nested_recipient_intent(wrapper, transfer), wallet)


@pytest.mark.parametrize("wrapper", ["proxy", "crowdloan"])
async def test_nested_recipient_requires_direct_initial_registration(setup, wrapper):
    chain, wallet, _, address = setup
    with pytest.raises(ValueError, match="initial registration cannot be wrapped"):
        await _compose_intent_call(
            chain, _nested_recipient_intent(wrapper, Transfer(address, 1)), wallet
        )


@pytest.mark.parametrize("wrapper", ["proxy", "crowdloan"])
async def test_imported_multisig_checks_nested_proxy_and_crowdloan_recipient(setup, wrapper):
    chain, wallet, key, address = setup
    registered(chain, key)
    adapter = pinned(_nested_recipient_intent(wrapper, Transfer(address, 1)))
    adapter.wrap_call = AsyncMock()
    with pytest.raises(ValueError, match="imported multisig"):
        await _compose_intent_call(chain, adapter, wallet)
    adapter.wrap_call.assert_not_awaited()


@pytest.mark.parametrize("scheme", [4, 6])
@pytest.mark.parametrize("typed_identities", ["real", "delegate", "both"])
async def test_announced_proxy_identity_addresses_preserve_guarded_call(
    setup, scheme, typed_identities
):
    from dataclasses import replace

    from bittensor.intents.proxy import ExecuteProxyAnnounced

    chain, wallet, recipient, address = setup
    real = Keypair.create_from_seed(bytes([92]) * 32, scheme)
    delegate = Keypair.create_from_seed(bytes([93]) * 32, scheme)
    for key in (real, delegate, recipient):
        registered(chain, key)
    canonical = ExecuteProxyAnnounced(
        delegate_ss58=delegate.ss58_address,
        real_ss58=real.ss58_address,
        inner_op="transfer",
        inner_args=Transfer(address, 1).to_dict(),
    )
    expected, _ = await _compose_intent_call(chain, canonical, wallet)
    typed = replace(
        canonical,
        real_ss58=receiving_address(real)
        if typed_identities in ("real", "both")
        else real.ss58_address,
        delegate_ss58=receiving_address(delegate)
        if typed_identities in ("delegate", "both")
        else delegate.ss58_address,
    )
    chain.query = AsyncMock(wraps=chain.query)
    call, extras = await _compose_intent_call(chain, typed, wallet)
    # Identical bytes preserve the announced hash and avoid an outer batch's
    # NoNesting filter consuming the announcement while rejecting its payment.
    assert (call.module, call.function) == ("Proxy", "proxy_announced")
    assert bytes(call.data) == bytes(expected.data)
    inner = call.params["call"]
    assert (inner.module, inner.function) == ("Utility", "batch_all")
    guard, payment = inner.params["calls"]
    assert guard.function == "check_registered"
    assert guard.params["descriptor"] == registration_descriptor_value(
        bytes(recipient.hashed_descriptor)
    )
    assert payment.params["dest"] == recipient.ss58_address
    finalized_hash = await chain.block_hash(await chain.finalized_block_number())
    assert extras["hashed_registration_finalized_at"] == finalized_hash
    for name, key in (("real", real), ("delegate", delegate)):
        if typed_identities in (name, "both"):
            chain.query.assert_any_await(
                "HashedAccounts", "Accounts", [key.ss58_address], block_hash=finalized_hash
            )


async def test_saved_announced_call_data_composes_through_executor(setup):
    """Saved announcement bytes must not collide with the multisig pin attribute.

    ``ExecuteProxyAnnounced.announced_call_data`` is distinct from
    ``MultisigIntentAdapter.inner_call_data``. Using the pin name would make
    ``_compose_intent_call`` skip ``build()`` and return ``None``, blocking
    protected-account withdrawals after the delay.
    """
    from bittensor.intents.proxy import ExecuteProxyAnnounced, compose_announceable_call

    chain, wallet, key, address = setup
    registered(chain, key)
    real = Keypair.create_from_seed(bytes([92]) * 32, 6)
    delegate = Keypair.create_from_seed(bytes([93]) * 32, 6)
    registered(chain, real)
    registered(chain, delegate)

    transfer = Transfer(address, 1)
    inner, call_hash, _ = await compose_announceable_call(
        chain, transfer, real.ss58_address, wallet
    )
    saved = "0x" + bytes(inner.data).hex()
    assert call_hash == "0x" + bytes(inner.call_hash).hex()

    rebuilt = ExecuteProxyAnnounced(
        delegate_ss58=delegate.ss58_address,
        real_ss58=real.ss58_address,
        inner_op="transfer",
        # Drifted args would rebuild a different call; saved bytes win.
        inner_args=Transfer(address, 2).to_dict(),
        announced_call_data=saved,
    )
    assert not hasattr(rebuilt, "inner_call_data") or rebuilt.inner_call_data is None
    call, _ = await _compose_intent_call(chain, rebuilt, wallet)
    assert call is not None
    assert (call.module, call.function) == ("Proxy", "proxy_announced")
    assert bytes(call.params["call"].data) == bytes(inner.data)
    assert "0x" + bytes(call.params["call"].call_hash).hex() == call_hash


@pytest.mark.parametrize("identity", ["real", "delegate"])
@pytest.mark.parametrize("state", ["missing", "mismatch", "unavailable", "no_finality", "disabled"])
async def test_announced_proxy_rejects_unverified_identity_before_submission(
    setup, identity, state
):
    from bittensor.intents.proxy import ExecuteProxyAnnounced

    chain, wallet, key, address = setup
    registered(chain, key)
    intent = ExecuteProxyAnnounced(
        delegate_ss58=address if identity == "delegate" else ALICE,
        real_ss58=address if identity == "real" else BOB,
        inner_op="transfer",
        inner_args=Transfer(BOB, 1).to_dict(),
    )
    query = chain.query

    async def query_at(module, storage_function, params=None, block_hash=None):
        if (module, storage_function) == ("HashedAccounts", "Accounts") and block_hash:
            if state == "missing":
                return None
            if state == "unavailable":
                raise RuntimeError("finalized state unavailable")
            if state == "mismatch":
                other = Keypair.create_from_seed(bytes([94]) * 32, CRYPTO_HASHED)
                return {"descriptor": descriptor_value(bytes(other.hashed_descriptor))}
        return await query(module, storage_function, params, block_hash)

    chain.query = AsyncMock(side_effect=query_at)
    if state == "no_finality":
        block_hash = chain.block_hash

        async def missing_finalized_hash(block=None):
            return await block_hash(block) if block == 0 else None

        chain.block_hash = AsyncMock(side_effect=missing_finalized_hash)
    if state == "disabled":
        chain.seed("AdminUtils", "HashedAccountsEnabled", [], False)
    error, message = {
        "missing": (ValueError, "registration is not finalized"),
        "mismatch": (ValueError, "descriptor does not match"),
        "unavailable": (RuntimeError, "finalized state unavailable"),
        "no_finality": (ValueError, "could not verify finalized"),
        "disabled": (ValueError, "not supported"),
    }[state]
    with pytest.raises(error, match=message):
        await Executor(chain).execute(intent, wallet)
    assert not chain.submissions


@pytest.mark.parametrize("scheme", [4, 6])
@pytest.mark.parametrize("selector", ["default", "ss58", "receiving"])
@pytest.mark.parametrize("owner_state", ["standard", "unregistered", "registered"])
@pytest.mark.parametrize("hotkey_registered", [False, True])
async def test_association_checks_default_and_local_hashed_hotkey_owner(
    setup, tmp_path, monkeypatch, scheme, selector, owner_state, hotkey_registered
):
    from bittensor.intents.association import AssociateHotkey

    chain, _, _, _ = setup
    hotkey = Keypair.create_from_seed(on_curve_seed(91, scheme), scheme)
    coldkey = (
        Keypair(ss58_address=ALICE)
        if owner_state == "standard"
        else Keypair.create_from_seed(on_curve_seed(92, scheme), scheme)
    )
    wallet = Wallet("association", path=str(tmp_path))
    wallet.coldkeypub_file.set_keypair(coldkey.public_only(), encrypt=False)
    wallet.hotkeypub_file.set_keypair(hotkey.public_only(), encrypt=False)
    if owner_state == "registered":
        registered(chain, coldkey)
    if hotkey_registered:
        registered(chain, hotkey)
    monkeypatch.setattr(Wallet, "coldkey", property(lambda _: pytest.fail("private coldkey read")))
    monkeypatch.setattr(Wallet, "hotkey", property(lambda _: pytest.fail("private hotkey read")))
    address = {
        "default": None,
        "ss58": hotkey.ss58_address,
        "receiving": receiving_address(hotkey),
    }[selector]
    intent = AssociateHotkey(address)
    if owner_state != "registered":
        with pytest.raises(ValueError, match="registered hashed coldkey owner"):
            await _compose_intent_call(chain, intent, wallet)
    elif not hotkey_registered:
        with pytest.raises(ValueError, match="recipient is not registered"):
            await _compose_intent_call(chain, intent, wallet)
    else:
        call, _ = await _compose_intent_call(chain, intent, wallet)
        guard, associate = call.params["calls"]
        assert guard.function == "check_registered"
        assert associate.function == "try_associate_hotkey"
        assert associate.params["hotkey"] == hotkey.ss58_address
    assert not chain.submissions


async def test_association_checks_proxy_origin_instead_of_delegate(setup):
    from bittensor.intents.association import AssociateHotkey

    chain, wallet, hotkey, address = setup
    owner = Keypair.create_from_seed(bytes([92]) * 32, 6)
    registered(chain, hotkey)
    registered(chain, owner)
    call, _ = await _compose_intent_call(
        chain, AssociateHotkey(address), wallet, proxy_for=owner.ss58_address
    )
    assert call.function == "proxy"
    assert call.params["call"].params["calls"][0].function == "check_registered"
    wallet.coldkeypub = owner.public_only()
    with pytest.raises(ValueError, match="registered hashed coldkey owner"):
        await _compose_intent_call(chain, AssociateHotkey(address), wallet, proxy_for=ALICE)
    assert not chain.submissions


@pytest.mark.parametrize("wrapper", ["proxy", "threshold_1", "multisig", "multisig_proxy"])
@pytest.mark.parametrize("typed", [False, True])
async def test_batch_rejects_nested_recipient_guard_before_signing(
    setup, monkeypatch, wrapper, typed
):
    chain, wallet, key, address = setup
    registered(chain, key)
    transfer = Transfer(
        address if typed else key.ss58_address,
        1,
        hashed_descriptor=None if typed else bytes(key.hashed_descriptor),
    )
    if wrapper in ("proxy", "multisig_proxy"):
        child = _nested_recipient_intent("proxy", transfer)
    else:
        child = transfer
    if wrapper in ("threshold_1", "multisig_proxy"):
        child = MultisigThreshold1(other_signatories=[BOB], call=child.to_dict())
    elif wrapper == "multisig":
        child = MultisigExecute(
            threshold=2,
            other_signatories=[BOB],
            call=child.to_dict(),
            timepoint={"height": 10, "index": 0},
        )
    # A later child must never commit after the proxy consumes its announcement
    # or multisig consumes its approvals but the nested batch is filtered out.
    intent = Batch([child, Transfer(BOB, 1)])
    chain.sign = AsyncMock(side_effect=AssertionError("must reject before signing"))
    with pytest.raises(ValueError, match=r"guarded account payment.*directly"):
        await Executor(chain).execute(intent, wallet, shielded=False)
    chain.sign.assert_not_awaited()
    assert not chain.submissions


async def test_batch_allows_announced_proxy_without_recipient_guard(setup):
    chain, wallet, _, _ = setup
    child = _nested_recipient_intent("proxy", Transfer(BOB, 1))
    call, _ = await _compose_intent_call(chain, Batch([child, Transfer(BOB, 1)]), wallet)
    assert call.function == "batch_all"
    assert [child.function for child in call.params["calls"]] == [
        "proxy_announced",
        "transfer_keep_alive",
    ]


@pytest.mark.parametrize("code", [4, 6, 7, 10, 12])
async def test_off_curve_rotating_recipient_keeps_registration_batch(code):
    # Finding #3: Descriptor-bearing receiving addresses for off-curve rotating recipients
    # must preserve atomic HashedAccounts.register so first-payment registration is never dropped.
    chain = FakeSubstrate()
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], True)
    chain.seed_constant("HashedAccounts", "MldsaAccountProfiles", "0x0405")
    chain.seed_constant("HashedAccounts", "FalconAccountProfiles", "0x06070809")
    chain.seed_constant("HashedAccounts", "RegistrationDeposit", RESERVE)
    chain.seed_constant("HashedAccounts", "MlDsaRegistrationDeposit", RESERVE)
    chain.seed("System", "Account", [ALICE], {"data": {"free": 10**12, "frozen": 0}})
    key = Keypair.create_from_seed(off_curve_seed(91, code), code)
    address = receiving_address(key)
    executor = Executor(chain)
    plan = await executor.plan(Transfer(address, 1), dev_wallet())
    assert (plan.call.module, plan.call.function) == ("Utility", "batch_all")
    guard, transfer = plan.call.params["calls"]
    assert (guard.module, guard.function) == ("HashedAccounts", "register")
    assert (transfer.module, transfer.function) == ("Balances", "transfer_keep_alive")
    assert transfer.params["dest"] == key.ss58_address
    preview = await executor.preflight(Transfer(address, 1), dev_wallet())
    assert preview.registration_sponsorship is not None
    assert preview.account_registration


@pytest.mark.parametrize("code", [4, 6, 7, 10, 12])
async def test_off_curve_rotating_coldkey_swap_keeps_registration(code):
    """Coldkey swap enforces allows_coldkey_swap(old, new), so off-curve targets still register."""
    chain = FakeSubstrate()
    chain.seed("AdminUtils", "HashedAccountsEnabled", [], True)
    chain.seed_constant("HashedAccounts", "MldsaAccountProfiles", "0x0405")
    chain.seed_constant("HashedAccounts", "FalconAccountProfiles", "0x06070809")
    chain.seed_constant("HashedAccounts", "RegistrationDeposit", RESERVE)
    chain.seed_constant("HashedAccounts", "MlDsaRegistrationDeposit", RESERVE)
    chain.seed("System", "Account", [ALICE], {"data": {"free": 10**12, "frozen": 0}})
    key = Keypair.create_from_seed(off_curve_seed(91, code), code)
    address = receiving_address(key)
    executor = Executor(chain)
    plan = await executor.plan(AnnounceColdkeySwap(address), dev_wallet())
    assert (plan.call.module, plan.call.function) == ("Utility", "batch_all")
    guard, announcement = plan.call.params["calls"]
    assert (guard.module, guard.function) == ("HashedAccounts", "register")
    assert (announcement.module, announcement.function) == (
        "SubtensorModule",
        "announce_coldkey_swap_v2",
    )
    assert announcement.params == {"new_coldkey": key.ss58_address}
    with pytest.raises(ValueError, match="registration is not finalized"):
        await executor.plan(SwapColdkeyAnnounced(address), dev_wallet())
