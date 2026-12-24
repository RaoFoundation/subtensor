"""A credit to an AML-listed address logs `Credited` and `Frozen`: it was not paid."""

from eth_utils import keccak

from bittensor import rails

PORTAL = "0x" + "11" * 20
FROZEN = "0x" + keccak(text="Frozen(uint64,address,uint8,uint16,uint64)").hex()


def _topic(n: int) -> str:
    return "0x" + n.to_bytes(32, "big").hex()


def test_a_frozen_credit_is_found_by_its_nonce_and_portal():
    receipt = {
        "logs": [{"address": PORTAL.upper().replace("0X", "0x"), "topics": [FROZEN, _topic(7)]}]
    }
    assert rails.frozen_in(receipt, PORTAL, 7)
    assert not rails.frozen_in(receipt, PORTAL, 8)
    assert not rails.frozen_in(receipt, "0x" + "22" * 20, 7)
    assert not rails.frozen_in({"logs": []}, PORTAL, 7)
