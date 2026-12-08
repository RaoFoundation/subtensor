"""Burned registration always submits `register_limit` with a cost cap."""

import pytest

from bittensor.balance import Balance
from bittensor.cli.call import _shield_policy_for_target
from bittensor.intents import UNBOUNDED, BurnedRegister
from bittensor.result import BittensorError, ChainError
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import BOB_HOT, dev_wallet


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


@pytest.mark.parametrize("function", ["register_limit", "burned_register"])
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
