"""Burned registration always submits `register_limit` with a cost cap."""

import pytest

from bittensor.balance import Balance
from bittensor.cli import context as cli_context
from bittensor.executor import _compose_intent_call
from bittensor.intents import UNBOUNDED, BurnedRegister
from bittensor.result import BittensorError
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import BOB_HOT, dev_wallet
from tests.unit import test_cli
from tests.unit.test_multisig_pinned_staking import opening, setup  # noqa: F401

fake = test_cli.fake
wallet_dir = test_cli.wallet_dir


def burn(chain, rao):
    chain.seed("SubtensorModule", "Burn", [1], rao)


async def test_explicit_max_burn_is_the_limit():
    chain = FakeSubstrate()
    burn(chain, 10**9)
    call = await BurnedRegister(1, BOB_HOT, max_burn_tao="2.5").build(chain, dev_wallet())
    assert (call.module, call.function) == ("SubtensorModule", "register_limit")
    assert call.params == {"netuid": 1, "hotkey": BOB_HOT, "limit_price": 2_500_000_000}


async def test_limit_defaults_to_current_cost_plus_tolerance():
    chain = FakeSubstrate()
    burn(chain, 10**9)
    call = await BurnedRegister(1, BOB_HOT).build(chain, dev_wallet())
    assert call.params["limit_price"] == 1_050_000_000
    call = await BurnedRegister(1, BOB_HOT, rate_tolerance=0).build(chain, dev_wallet())
    assert call.params["limit_price"] == 10**9


def test_spend_is_bounded_only_by_an_explicit_cap():
    assert BurnedRegister(1, BOB_HOT, max_burn_tao=2).spend() == Balance.from_tao(2)
    assert BurnedRegister(1, BOB_HOT).spend() is UNBOUNDED


@pytest.mark.parametrize("tolerance", [-0.01, 1])
def test_rejects_tolerance_outside_a_fraction(tolerance):
    with pytest.raises(BittensorError, match="rate_tolerance"):
        BurnedRegister(1, BOB_HOT, rate_tolerance=tolerance)


async def test_later_approval_keeps_the_approved_limit(setup):  # noqa: F811
    chain, _ = setup
    burn(chain, 10**9)
    adapter, original = await opening(chain, BurnedRegister(1, BOB_HOT))
    burn(chain, 2 * 10**9)
    _, later = await _compose_intent_call(chain, adapter, dev_wallet("//Bob"))
    assert later["multisig_call_data"] == original["multisig_call_data"]


class TestSubnetsRegisterMaxBurn:
    @pytest.fixture()
    def captured(self, fake, monkeypatch):
        intents = []
        monkeypatch.setattr(
            cli_context.AppContext, "submit", lambda self, intent, **kwargs: intents.append(intent)
        )
        return intents

    def test_passes_max_burn_to_the_intent(self, captured):
        result = test_cli.invoke("subnets", "register", "--netuid", "1", "--max-burn", "2.5")
        assert result.exit_code == 0, result.output
        assert captured[0].max_burn_tao == Balance.from_tao("2.5")

    @pytest.mark.parametrize(
        ("args", "message"),
        [
            (["--netuid", "1", "--pow"], "pass --pow or --max-burn, not both"),
            (["--netuid", "0"], "--max-burn is unavailable on root"),
        ],
    )
    def test_rejects_max_burn_without_a_burned_registration(self, captured, args, message):
        result = test_cli.invoke("subnets", "register", *args, "--max-burn", "1", "--yes")
        assert result.exit_code == 2
        assert message in result.output
        assert not captured
