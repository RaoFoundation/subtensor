"""Conformance and behavior tests for ``bittensor.http_auth_evm`` (btauth/1-evm).

The golden vector here is duplicated in the signed-requests guide
(docs/guides/signed-requests.mdx): it is the cross-language conformance fixture.
"""

from __future__ import annotations

import pytest
from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_utils import keccak

from bittensor import http_auth, http_auth_evm

# The first development key of anvil and hardhat: public, and worth nothing.
KEY = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
ADDRESS = "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266"
BASE = 8453
PAYER = f"evm:{BASE}:{ADDRESS}"
RECEIVER = "5FHneW46xGXgs5mUiveU4sbTyGBzmstUspZC92UhjJM694ty"
FIXED_NONCE = 1_752_076_800_000_000_000  # 2025-07-09T16:00:00Z in ns
BODY = b'{"prompt": "hello"}'
METHOD = "POST"
PATH = "/generate?stream=false"

GOLDEN_PAYLOAD = b"""btauth/1-evm
secp256k1
POST
/generate?stream=false
341c57448e531310fbbe83f44cea2a5e838bd9e8a6b82b269f01d0dbbc23c3cc
1752076800000000000
evm:8453:0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266
5FHneW46xGXgs5mUiveU4sbTyGBzmstUspZC92UhjJM694ty"""
GOLDEN_DIGEST = "5967fab4a9253a9664a620f388ff295736f30dd020ed7efa2e01ca3c998cf677"
GOLDEN_SIGNATURE = (
    "0xe31790a2442dc2a5ed5434a388becf3074106313bb00cd490a7654e5194243283"
    "d783c7bedb2f24b8f019f9036ec60ede3b9a9c6676c6b5f30f9cdb29f8dc1441c"
)

# A contract wallet on Base, and a wallet that its factory has not deployed yet.
WALLET = "0x00000000000000000000000000000000000a11e7"
FACTORY = "0x00000000000000000000000000000000000fac70"
MAGIC = bytes.fromhex("1626ba7e") + bytes(28)
SUFFIX = bytes.fromhex("6492" * 16)
IS_VALID_SIGNATURE = keccak(text="isValidSignature(bytes32,bytes)")[:4]
AGGREGATE3 = keccak(text="aggregate3((address,bool,bytes)[])")[:4]
ORDER = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141


def signed(**changes) -> dict[str, str]:
    arguments = {
        "chain_id": BASE,
        "method": METHOD,
        "path": PATH,
        "body": BODY,
        "receiver_ss58": RECEIVER,
        "nonce_ns": FIXED_NONCE,
    }
    arguments.update(changes)
    return http_auth_evm.sign(KEY, **arguments)


def verify(headers, body=BODY, **changes):
    arguments = {
        "method": METHOD,
        "path": PATH,
        "self_hotkey_ss58": RECEIVER,
        "now_ns": FIXED_NONCE + 10**9,
        "nonce_store": http_auth.InMemoryNonceStore(),
    }
    arguments.update(changes)
    return http_auth_evm.verify(headers, body, **arguments)


def wallet_headers(signature: bytes, payer: str = f"evm:{BASE}:{WALLET}") -> dict[str, str]:
    return http_auth_evm.headers_for(
        payer=payer, receiver_ss58=RECEIVER, nonce_ns=FIXED_NONCE, signature=signature
    )


def wallet_digest(payer: str = f"evm:{BASE}:{WALLET}") -> bytes:
    return http_auth_evm.digest(
        http_auth_evm.build_payload(
            method=METHOD,
            path=PATH,
            body=BODY,
            nonce_ns=FIXED_NONCE,
            payer=payer,
            receiver_ss58=RECEIVER,
        )
    )


class Chain:
    """A chain that answers read-only calls from a table, and keeps what it was asked."""

    def __init__(self, answer):
        self.answer = answer
        self.asked: list[tuple[int, dict]] = []

    def __call__(self, chain_id: int, call: dict) -> str:
        self.asked.append((chain_id, call))
        result = self.answer(chain_id, call)
        if isinstance(result, Exception):
            raise result
        return "0x" + result.hex()


# ---------------------------------------------------------------- the wire format


def test_the_payload_and_the_signature_are_the_golden_ones():
    payload = http_auth_evm.build_payload(
        method="post",
        path=PATH,
        body=BODY,
        nonce_ns=FIXED_NONCE,
        payer=PAYER,
        receiver_ss58=RECEIVER,
    )
    assert payload == GOLDEN_PAYLOAD
    assert http_auth_evm.digest(payload).hex() == GOLDEN_DIGEST
    assert signed() == {
        "X-Bittensor-Version": "1",
        "X-Bittensor-Scheme": "evm",
        "X-Bittensor-Payer": PAYER,
        "X-Bittensor-Receiver": RECEIVER,
        "X-Bittensor-Nonce": str(FIXED_NONCE),
        "X-Bittensor-Signature": GOLDEN_SIGNATURE,
    }


def test_a_key_is_verified_without_a_chain():
    caller = verify(signed())
    assert caller == http_auth_evm.EvmCaller(
        payer=PAYER, chain_id=BASE, address=ADDRESS, nonce_ns=FIXED_NONCE, contract_wallet=False
    )
    # Header names are matched without regard to case.
    assert verify({name.lower(): value for name, value in signed().items()}).payer == PAYER


def test_a_credit_key_has_one_spelling():
    assert http_auth_evm.credit_key(BASE, ADDRESS.upper().replace("0X", "0x")) == PAYER
    assert http_auth_evm.parse_credit_key(PAYER) == (BASE, ADDRESS)
    for spelling in (
        ADDRESS,  # no chain
        f"evm:{ADDRESS}",
        f"evm:08453:{ADDRESS}",
        f"evm:{BASE}:{ADDRESS.upper().replace('0X', '0x')}",
        f"evm:{BASE}:{ADDRESS[2:]}",
        f"evm:-1:{ADDRESS}",
        f"evm:{BASE}:{ADDRESS}00",
        f"EVM:{BASE}:{ADDRESS}",
        f"ss58:{BASE}:{ADDRESS}",
    ):
        with pytest.raises(ValueError):
            http_auth_evm.parse_credit_key(spelling)
        headers = signed()
        headers["X-Bittensor-Payer"] = spelling
        with pytest.raises(http_auth.MalformedAuth):
            verify(headers)


# ---------------------------------------------------------------- what a signature covers


@pytest.mark.parametrize(
    "tamper",
    [
        {"body": b'{"prompt": "hullo"}'},
        {"method": "PUT"},
        {"path": "/generate?stream=true"},
    ],
)
def test_a_signature_is_for_one_request(tamper):
    arguments = dict(tamper)
    body = arguments.pop("body", BODY)
    with pytest.raises(http_auth.BadSignature):
        verify(signed(), body, **arguments)


def test_a_signature_is_for_one_payer_on_one_chain():
    # The same key on Ethereum is another payer: its signature for Base does not serve.
    headers = signed()
    headers["X-Bittensor-Payer"] = f"evm:1:{ADDRESS}"
    with pytest.raises(http_auth.BadSignature):
        verify(headers)
    assert verify(signed(chain_id=1)).payer == f"evm:1:{ADDRESS}"
    # Nor does it serve another address.
    headers = signed()
    headers["X-Bittensor-Payer"] = f"evm:{BASE}:0x{'11' * 20}"
    with pytest.raises(http_auth.BadSignature):
        verify(headers)


def test_a_request_is_for_one_receiver():
    other = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
    with pytest.raises(http_auth.WrongReceiver):
        verify(signed(), self_hotkey_ss58=other)
    headers = signed()
    del headers["X-Bittensor-Receiver"]
    with pytest.raises(http_auth.WrongReceiver):
        verify(headers)


def test_headers_of_another_shape_are_refused():
    for change in (
        {"X-Bittensor-Version": "2"},
        {"X-Bittensor-Scheme": "sr25519"},
        {"X-Bittensor-Nonce": "soon"},
        {"X-Bittensor-Nonce": "-1"},
        # Past Python's limit on the digits of an int: refused, not a crash.
        {"X-Bittensor-Nonce": "9" * 4_301},
        {"X-Bittensor-Signature": "0xzz"},
        # A request is a hotkey's or a payer's, not both.
        {"X-Bittensor-Hotkey": RECEIVER},
    ):
        with pytest.raises(http_auth.MalformedAuth):
            verify({**signed(), **change})
    for missing in ("X-Bittensor-Scheme", "X-Bittensor-Payer", "X-Bittensor-Signature"):
        headers = signed()
        del headers[missing]
        with pytest.raises(http_auth.MalformedAuth):
            verify(headers)


def test_a_request_is_fresh_and_is_taken_once():
    with pytest.raises(http_auth.StaleRequest):
        verify(signed(), now_ns=FIXED_NONCE + 11 * 10**9)
    with pytest.raises(http_auth.StaleRequest):
        verify(signed(), now_ns=FIXED_NONCE - 3 * 10**9)
    store = http_auth.InMemoryNonceStore()
    verify(signed(), nonce_store=store)
    with pytest.raises(http_auth.ReplayedRequest):
        verify(signed(), nonce_store=store)
    # A request that fails leaves no trace in the store.
    store = http_auth.InMemoryNonceStore()
    with pytest.raises(http_auth.BadSignature):
        verify(signed(), b"other", nonce_store=store)
    verify(signed(), nonce_store=store)


def test_only_the_lower_of_two_twin_signatures_is_a_keys():
    signature = bytes.fromhex(GOLDEN_SIGNATURE[2:])
    r, s, v = signature[:32], int.from_bytes(signature[32:64], "big"), signature[64]
    twin = r + (ORDER - s).to_bytes(32, "big") + bytes([55 - v])
    headers = signed()
    headers["X-Bittensor-Signature"] = "0x" + twin.hex()
    with pytest.raises(http_auth.BadSignature):
        verify(headers)
    # Nor is a recovery byte outside 27 and 28.
    headers["X-Bittensor-Signature"] = "0x" + (signature[:64] + bytes([v - 27])).hex()
    with pytest.raises(http_auth.BadSignature):
        verify(headers)


# ---------------------------------------------------------------- contract wallets


def test_a_contract_wallet_is_asked_on_the_payers_chain():
    signature = b"\x01" * 97
    chain = Chain(lambda chain_id, call: MAGIC)
    caller = verify(wallet_headers(signature), eth_call=chain)

    assert caller.payer == f"evm:{BASE}:{WALLET}"
    assert caller.contract_wallet
    # One question, to the wallet, on Base: is this signature over this digest yours?
    ((asked_chain, call),) = chain.asked
    assert asked_chain == BASE
    assert call["to"] == WALLET
    data = bytes.fromhex(call["data"][2:])
    assert data[:4] == IS_VALID_SIGNATURE
    assert abi_decode(["bytes32", "bytes"], data[4:]) == (wallet_digest(), signature)
    # The question has a bound on its work: a request that nobody authenticated yet
    # makes the service ask it.
    assert set(call) == {"to", "data", "gas"}
    assert call["gas"] == hex(http_auth_evm.WALLET_CALL_GAS) == "0x2dc6c0"


def test_the_service_sets_the_most_gas_that_a_question_uses():
    chain = Chain(lambda chain_id, call: MAGIC)
    verify(wallet_headers(b"\x01" * 97), eth_call=chain, call_gas=250_000)
    chain.answer = multicall([(True, b""), (True, MAGIC)])
    verify(wallet_headers(wrapped(b"\x02" * 65)), eth_call=chain, call_gas=250_000)
    assert [call["gas"] for _, call in chain.asked] == [hex(250_000)] * 2


@pytest.mark.parametrize(
    "answer",
    [
        bytes(32),
        bytes.fromhex("ffffffff") + bytes(28),
        # The right four bytes with others after them is not the answer.
        bytes.fromhex("1626ba7e") + bytes(27) + b"\x01",
        b"",
        MAGIC + bytes(32),
        RuntimeError("execution reverted"),
    ],
)
def test_a_wallet_that_does_not_say_yes_says_no(answer):
    chain = Chain(lambda chain_id, call: answer)
    with pytest.raises(http_auth.BadSignature):
        verify(wallet_headers(b"\x01" * 97), eth_call=chain)
    assert len(chain.asked) == 1


def test_without_a_chain_only_keys_verify():
    with pytest.raises(http_auth.BadSignature):
        verify(wallet_headers(b"\x01" * 97))
    assert verify(signed()).payer == PAYER


def test_the_chain_is_asked_only_after_the_cheaper_checks():
    chain = Chain(lambda chain_id, call: MAGIC)
    with pytest.raises(http_auth.WrongReceiver):
        verify(wallet_headers(b"\x01" * 97), eth_call=chain, self_hotkey_ss58="5Other")
    with pytest.raises(http_auth.StaleRequest):
        verify(wallet_headers(b"\x01" * 97), eth_call=chain, now_ns=FIXED_NONCE + 60 * 10**9)
    assert chain.asked == []


def test_a_keys_signature_for_a_wallets_address_goes_to_the_wallet():
    # 65 bytes that recover to another address: the owner of a wallet signs like this.
    owner_signature = bytes.fromhex(GOLDEN_SIGNATURE[2:])
    chain = Chain(lambda chain_id, call: MAGIC)
    assert verify(wallet_headers(owner_signature), eth_call=chain).contract_wallet
    assert len(chain.asked) == 1


# ---------------------------------------------------------------- wallets not deployed yet


def wrapped(inner: bytes, deployment: bytes = b"\xde\xad") -> bytes:
    return abi_encode(["address", "bytes", "bytes"], [FACTORY, deployment, inner]) + SUFFIX


def multicall(results):
    return lambda chain_id, call: abi_encode(["(bool,bytes)[]"], [results])


def test_a_wallet_that_is_not_deployed_is_deployed_and_asked_in_one_read():
    inner = b"\x02" * 65
    chain = Chain(multicall([(True, b""), (True, MAGIC)]))
    caller = verify(wallet_headers(wrapped(inner)), eth_call=chain)

    assert caller.contract_wallet
    ((asked_chain, call),) = chain.asked
    assert asked_chain == BASE
    assert call["to"] == http_auth_evm.MULTICALL3
    assert call["gas"] == hex(http_auth_evm.WALLET_CALL_GAS)
    data = bytes.fromhex(call["data"][2:])
    assert data[:4] == AGGREGATE3
    ((deploy, ask),) = abi_decode(["(address,bool,bytes)[]"], data[4:])
    # First the factory's own call, which may fail: the wallet may be deployed already.
    assert deploy == (FACTORY, True, b"\xde\xad")
    # Then the question to the wallet, with the signature that was wrapped.
    assert ask[0] == WALLET and ask[1] is True
    assert ask[2][:4] == IS_VALID_SIGNATURE
    assert abi_decode(["bytes32", "bytes"], ask[2][4:]) == (wallet_digest(), inner)


def test_a_deployed_wallet_answers_though_its_factory_refuses():
    chain = Chain(multicall([(False, b"already deployed"), (True, MAGIC)]))
    assert verify(wallet_headers(wrapped(b"\x02" * 65)), eth_call=chain).contract_wallet


@pytest.mark.parametrize(
    "results",
    [
        [(True, b""), (False, MAGIC)],
        [(True, b""), (True, bytes(32))],
        [(True, b""), (True, b"")],
        [(True, MAGIC)],
        [],
    ],
)
def test_a_wallet_that_cannot_be_asked_or_says_no_is_refused(results):
    chain = Chain(multicall(results))
    with pytest.raises(http_auth.BadSignature):
        verify(wallet_headers(wrapped(b"\x02" * 65)), eth_call=chain)


def test_a_wrapper_that_does_not_decode_is_refused():
    chain = Chain(multicall([(True, b""), (True, MAGIC)]))
    with pytest.raises(http_auth.BadSignature):
        verify(wallet_headers(b"\x07" * 40 + SUFFIX), eth_call=chain)
    assert chain.asked == []
    # And the multicall can be another one, where the chain has it elsewhere.
    elsewhere = "0x00000000000000000000000000000000000ca110"
    verify(wallet_headers(wrapped(b"\x02" * 65)), eth_call=chain, multicall3=elsewhere)
    assert chain.asked[0][1]["to"] == elsewhere


def test_a_key_with_whitespace_is_malformed():
    from bittensor import http_auth_evm as evm

    with pytest.raises(ValueError):
        evm.credit_key(8453, "0x" + "ab " * 13 + "a")
    assert evm.credit_key(8453, "0x" + "AB" * 20) == "evm:8453:0x" + "ab" * 20


def test_a_replay_is_refused_before_the_chain_is_asked():
    from bittensor.http_auth import InMemoryNonceStore

    store = InMemoryNonceStore()
    assert not store.seen("evm:8453:0x" + "ab" * 20, 7)
    assert store.check_and_store("evm:8453:0x" + "ab" * 20, 7)
    assert store.seen("evm:8453:0x" + "ab" * 20, 7)
