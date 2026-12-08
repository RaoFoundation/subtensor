"""Burned registration always submits `register_limit` with a cost cap."""

from types import SimpleNamespace
from unittest.mock import Mock

import pytest
import typer

from bittensor import calls
from bittensor.balance import Balance
from bittensor.cli.call import _shield_policy_for_target
from bittensor.cli.protected import _submit_protected_announcement
from bittensor.executor import Executor
from bittensor.intents import UNBOUNDED, Batch, BurnedRegister, MultisigExecute
from bittensor.result import BittensorError, ChainError
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import BOB, BOB_HOT, dev_wallet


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


async def test_typed_multisig_burned_registration_requires_fixed_ceiling():
    chain = FakeSubstrate()
    intent = MultisigExecute(
        threshold=2, other_signatories=[BOB], call=BurnedRegister(1, BOB_HOT).to_dict()
    )
    assert intent.mev_shield_required
    with pytest.raises(ValueError, match="explicit max_burn_tao"):
        await Executor(chain).execute(intent, dev_wallet())
