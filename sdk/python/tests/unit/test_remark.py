"""Remarks are sent with an event so the claim can be found on chain."""

from bittensor.intents import Remark
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import dev_wallet


async def test_remark_sends_utf8_bytes_with_event():
    call = await Remark("subnet 1 channel claim ✓").build(FakeSubstrate(), dev_wallet())
    assert (call.module, call.function) == ("System", "remark_with_event")
    assert call.params == {"remark": "subnet 1 channel claim ✓".encode()}
