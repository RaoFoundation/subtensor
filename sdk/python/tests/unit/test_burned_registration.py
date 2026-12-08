"""Burned registration always submits `register_limit` with a cost cap."""

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
import typer

from bittensor import calls
from bittensor.balance import Balance
from bittensor.cli.call import _shield_policy_for_target
from bittensor.cli.protected import _submit_protected_announcement
from bittensor.client import Client
from bittensor.executor import Executor
from bittensor.intents import UNBOUNDED, Batch, BurnedRegister, MultisigExecute
from bittensor.intents.crowdloan import CreateCrowdloan
from bittensor.intents.multisig import MultisigApprove
from bittensor.result import BittensorError, ChainError
from tests.harness.fake_substrate import FakeSubstrate, success_result
from tests.harness.samples import ALICE, BOB, BOB_HOT, dev_wallet


async def test_explicit_max_burn_is_the_limit():
    call = await BurnedRegister(1, BOB_HOT, max_burn_tao="2.5").build(FakeSubstrate(), dev_wallet())
    assert (call.module, call.function) == ("SubtensorModule", "register_limit")
    assert call.params == {"netuid": 1, "hotkey": BOB_HOT, "limit_price": 2_500_000_000}


async def test_limit_defaults_to_current_cost_plus_tolerance():
    chain = FakeSubstrate()
    chain.seed("SubtensorModule", "Burn", [7], 2 * 10**9)
    call = await BurnedRegister(7, BOB_HOT).build(chain, dev_wallet())
    assert call.params["limit_price"] == 2_100_000_000
    call = await BurnedRegister(7, BOB_HOT, rate_tolerance=0).build(chain, dev_wallet())
    assert call.params["limit_price"] == 2 * 10**9


@pytest.mark.parametrize("function", ["register_limit", "burned_register", "register"])
def test_raw_registration_calls_keep_the_required_shield(function):
    assert _shield_policy_for_target(f"SubtensorModule.{function}") == (True, True)


def test_spend_is_bounded_only_by_an_explicit_cap():
    assert BurnedRegister(1, BOB_HOT, max_burn_tao=2).spend() == Balance.from_tao(2)
    assert BurnedRegister(1, BOB_HOT).spend() is UNBOUNDED


@pytest.mark.parametrize("tolerance", [-0.01, 1])
def test_rejects_tolerance_outside_a_fraction(tolerance):
    with pytest.raises(BittensorError, match="rate_tolerance"):
        BurnedRegister(1, BOB_HOT, rate_tolerance=tolerance)


def test_limit_failure_remediation_names_the_limit():
    error = ChainError("", "RegistrationPriceLimitExceeded")
    assert "btcli subnets register --max-burn" in error.remediation
    assert "btcli tx burned-register --max-burn-tao" in error.remediation


@pytest.mark.parametrize("batch", [False, True])
def test_delayed_registration_requires_explicit_limit_before_announcing(batch):
    intent = BurnedRegister(1, BOB_HOT)
    if batch:
        intent = Batch([intent])
    app_ctx = SimpleNamespace(output=Mock())
    with pytest.raises(typer.Exit) as stopped:
        _submit_protected_announcement(app_ctx, intent, {})
    assert stopped.value.exit_code == 2
    assert "explicit maximum cost" in app_ctx.output.error.call_args.args[0]


@pytest.mark.parametrize("nested", [False, True])
async def test_uncapped_raw_burned_registration_is_refused(nested):
    chain = FakeSubstrate()
    call = calls.SubtensorModule.register(
        netuid=1, block_number=0, nonce=0, work=[], hotkey=BOB_HOT, coldkey=BOB_HOT
    )
    if nested:
        call = calls.Utility.batch_all(calls=[call])
    with pytest.raises(ValueError, match="register_limit"):
        await Executor(chain).submit_call(call, dev_wallet(), shielded=True)
    assert chain.submissions == []


async def test_capped_raw_registration_cannot_opt_out_of_shield():
    chain = FakeSubstrate()
    call = calls.SubtensorModule.register_limit(netuid=1, hotkey=BOB_HOT, limit_price=1)
    with pytest.raises(ValueError, match="MEV-shielded"):
        await Executor(chain).submit_call(call, dev_wallet(), shielded=False)
    assert chain.submissions == []


@pytest.mark.parametrize("multisig", [False, True])
@pytest.mark.parametrize(
    ("function", "expected_error"),
    [("burned_register", "register_limit"), ("register_limit", "MEV-shielded")],
)
async def test_raw_registration_tuple_checked_after_composition(multisig, function, expected_error):
    chain = FakeSubstrate()
    params = {"netuid": 1, "hotkey": BOB_HOT}
    if function == "register_limit":
        params["limit_price"] = 2
    call = ("SubtensorModule", function, params)
    client = Client("local", substrate=chain)
    submit = client.submit_call
    if multisig:
        group = await client.multisig([ALICE, BOB], 2)
        submit = group.approve

    with pytest.raises(ValueError, match=expected_error):
        await submit(call, dev_wallet(), shielded=False)
    assert not chain.submissions


async def test_typed_multisig_burned_registration_requires_fixed_ceiling():
    chain = FakeSubstrate()
    intent = MultisigExecute(
        threshold=2, other_signatories=[BOB], call=BurnedRegister(1, BOB_HOT).to_dict()
    )
    assert intent.mev_shield_required
    with pytest.raises(ValueError, match="explicit max_burn_tao"):
        await Executor(chain).execute(intent, dev_wallet())


@pytest.mark.parametrize(
    "approval",
    [
        {"op": "multisig_threshold_1"},
        {"op": "multisig_execute", "threshold": 2},
        {"op": "multisig_approve", "threshold": 2},
    ],
)
async def test_batch_retains_required_shield_and_requires_fixed_ceiling(approval):
    registration = BurnedRegister(1, BOB_HOT)
    child = {**approval, "other_signatories": [BOB], "call": registration.to_dict()}
    batch = Batch([child])
    assert batch.mev_shield_required
    chain = FakeSubstrate()
    with pytest.raises(ValueError, match="explicit max_burn_tao"):
        await Executor(chain).execute(batch, dev_wallet())
    assert chain.submissions == []


def test_hash_only_registration_approval_keeps_its_existing_shield_policy():
    approval = MultisigApprove(
        threshold=2,
        other_signatories=[BOB],
        call=BurnedRegister(1, BOB_HOT, max_burn_tao=2).to_dict(),
        timepoint={"height": 99, "index": 1},
    )
    assert not Batch([approval]).mev_shield_required


@pytest.mark.parametrize("mismatch", [None, "timepoint", "version"])
async def test_shielded_multisig_registration_retains_review_guards(monkeypatch, mismatch):
    chain = FakeSubstrate()
    compose = chain.compose

    async def versioned(call):
        composed = await compose(call)
        composed.spec_version = await chain.spec_version()
        return composed

    monkeypatch.setattr(chain, "compose", versioned)
    chain.seed("System", "Account", [ALICE], {"data": {"free": 10**12}})
    client = Client("local", substrate=chain)
    group = await client.multisig([ALICE, BOB], 2)
    call = calls.SubtensorModule.register_limit(netuid=1, hotkey=BOB_HOT, limit_price=2 * 10**9)
    composed = await chain.compose(call)
    call_hash = "0x" + composed.call_hash.hex()
    when = {"height": 99, "index": 1}
    chain.seed("Multisig", "Multisigs", [group.address, call_hash], {"when": when})
    sign = AsyncMock(return_value=success_result())
    monkeypatch.setattr(client._executor, "_submit_encrypted_call", sign)
    expected_when = {**when, "index": 2} if mismatch == "timepoint" else when
    expected_spec = await chain.spec_version() + int(mismatch == "version")

    if mismatch:
        error = ChainError if mismatch == "timepoint" else ValueError
        with pytest.raises(error, match=mismatch if mismatch == "timepoint" else "specVersion"):
            await group.approve(
                call,
                dev_wallet(),
                expected_timepoint=expected_when,
                expected_spec_version=expected_spec,
            )
        sign.assert_not_awaited()
    else:
        receipt = await group.approve(
            call,
            dev_wallet(),
            expected_timepoint=expected_when,
            expected_spec_version=expected_spec,
        )
        assert receipt.success
        assert sign.await_args.args[0].params["maybe_timepoint"] == when
        assert sign.await_args.kwargs["expected_spec_version"] == expected_spec


async def test_shield_signs_both_envelopes_at_the_reviewed_runtime(monkeypatch):
    chain = FakeSubstrate()
    chain.mev_key = bytes(1184)
    expected_spec = await chain.spec_version()
    compose = chain.compose

    async def versioned(call):
        composed = await compose(call)
        composed.spec_version = expected_spec
        return composed

    inner = AsyncMock(return_value=(b"inner", "0xinner"))
    carrier = AsyncMock(return_value=success_result())
    monkeypatch.setattr(chain, "compose", versioned)
    monkeypatch.setattr(chain, "sign_extrinsic", inner)
    monkeypatch.setattr(chain, "submit", carrier)
    monkeypatch.setattr("bittensor.executor._core.encrypt_mlkem768", lambda *_a, **_kw: b"sealed")
    result = await Executor(chain)._submit_encrypted_call(
        b"registration",
        dev_wallet().coldkey,
        {},
        period=8,
        wait_for_inclusion=False,
        wait_for_finalization=False,
        expected_spec_version=expected_spec,
    )
    assert result.success
    assert inner.await_args.kwargs["expected_spec_version"] == expected_spec
    assert carrier.await_args.kwargs["expected_spec_version"] == expected_spec


@pytest.mark.parametrize("capped", [False, True])
async def test_raw_crowdloan_validates_the_stored_registration(capped):
    from bittensor.shielding import burned_registration_requires_shield

    chain = FakeSubstrate()
    inner = (
        calls.SubtensorModule.register_limit(netuid=1, hotkey=BOB_HOT, limit_price=2)
        if capped
        else calls.SubtensorModule.burned_register(netuid=1, hotkey=BOB_HOT)
    )
    call = calls.Crowdloan.create(
        deposit=1, min_contribution=1, cap=2, end=200, call=inner, target_address=None
    )
    if capped:
        assert await burned_registration_requires_shield(chain, call)
    else:
        with pytest.raises(ValueError, match="register_limit"):
            await burned_registration_requires_shield(chain, call)


@pytest.mark.parametrize("batched", [False, True])
async def test_semantic_crowdloan_registration_uses_shield(monkeypatch, batched):
    chain = FakeSubstrate()
    chain.seed_default("System", "Account", {"data": {"free": 10**12, "frozen": 0}})
    executor = Executor(chain)
    submit = AsyncMock(return_value=success_result())
    monkeypatch.setattr(executor, "_submit_encrypted_call", submit)
    registration = BurnedRegister(1, BOB_HOT, max_burn_tao=2)
    intent = CreateCrowdloan(1, 1, 2, 200, call=registration.to_dict())
    if batched:
        intent = Batch([intent])

    assert (await executor.execute(intent, dev_wallet(), shielded=False)).success
    submit.assert_awaited_once()
    assert not chain.submissions
