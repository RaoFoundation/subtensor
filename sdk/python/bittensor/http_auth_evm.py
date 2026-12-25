"""Requests signed by a payer on another chain: the ``btauth/1-evm`` protocol.

A payer that bought service credits through the canonical rails is an address on an
EVM chain, not a hotkey. The service credits *the chain and the address together*
(``evm:8453:0x…`` for Base) and the payer signs its requests with the same identity.
This module is the reference for both sides. It follows :mod:`bittensor.http_auth`:
the same headers, the same payload lines, the same freshness window and replay
store. Only the sender line, the signature and the protocol tag differ.

The payer is one of two things, and the service need not know which:

- **A key** (an externally owned account). The signature is 65 bytes and recovers
  to the address. Verifying it needs no chain at all.
- **A contract wallet** (a Safe, an ERC-4337 account). The wallet decides whether
  a signature is its own: the service asks the wallet *on the payer's chain* with
  ``isValidSignature`` (ERC-1271). A wallet that is not deployed yet says so
  through the factory that deploys it (EIP-6492): the service has the chain run
  the deployment and the question in one read-only call.

Client side, with a key::

    import bittensor as bt

    headers = bt.http_auth_evm.sign(
        "0x<private key>", chain_id=8453,
        method="POST", path="/generate", body=body,
        receiver_ss58=service_hotkey,
    )

Server side::

    caller = bt.http_auth_evm.verify(
        request_headers, raw_body,
        method="POST", path="/generate",
        self_hotkey_ss58=service_hotkey,
        eth_call=eth_call,          # (chain_id, {"to", "data", "gas"}) -> "0x…"
    )
    caller.payer        # "evm:8453:0x…", the account to debit

``eth_call`` is the service's own read access to the payer's chain. Without it
only keys verify, and a contract wallet's request fails as :class:`BadSignature`.

The same address on another chain is another payer. A contract wallet at an
address on one chain says nothing about who controls that address on another,
so a credit and a login never cross chains.

See the signed-requests guide (https://www.bittensor.com/docs/guides/signed-requests)
for the normative text and the golden vectors.
"""

from __future__ import annotations

import hashlib
import time
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Callable, Optional

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_account import Account
from eth_account.messages import encode_defunct
from eth_keys import keys
from eth_keys.exceptions import BadSignature as _BadKeySignature
from eth_keys.exceptions import ValidationError as _InvalidKeySignature
from eth_utils import keccak

from .http_auth import (
    DEFAULT_ALLOWED_SKEW,
    DEFAULT_MAX_AGE,
    HEADER_HOTKEY,
    HEADER_NONCE,
    HEADER_RECEIVER,
    HEADER_SIGNATURE,
    HEADER_VERSION,
    VERSION,
    BadSignature,
    MalformedAuth,
    NonceStore,
    ReplayedRequest,
    StaleRequest,
    WrongReceiver,
    _default_nonce_store,
)

PROTOCOL = "btauth/1-evm"
SCHEME = "evm"
#: The second line of the payload: the curve of every key that this scheme knows.
CURVE = "secp256k1"

HEADER_SCHEME = "X-Bittensor-Scheme"
HEADER_PAYER = "X-Bittensor-Payer"

#: Multicall3, at the same address on Base and on nearly every EVM chain. The check
#: of a wallet that is not deployed yet runs the deployment and the question
#: through it, in one read-only call.
MULTICALL3 = "0xcA11bde05977b3631167028862bE2a173976CA11"

#: What ``isValidSignature`` returns for a signature that the wallet takes (ERC-1271).
_ERC1271_MAGIC = bytes.fromhex("1626ba7e")
_IS_VALID_SIGNATURE = keccak(text="isValidSignature(bytes32,bytes)")[:4]
#: The last 32 bytes of a signature of a wallet that is not deployed yet (EIP-6492).
_ERC6492_SUFFIX = bytes.fromhex("6492" * 16)
_AGGREGATE3 = keccak(text="aggregate3((address,bool,bytes)[])")[:4]
# Half the order of secp256k1: a signature with a higher `s` has a twin that
# verifies too (EIP-2), so only the lower one is taken.
_HALF_ORDER = 0x7FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF5D576E7357A4501DDFE92F46681B20A0

#: The most gas that one question to a wallet may use on the payer's chain. A request
#: that nobody authenticated yet makes the service ask, so the work of one question has
#: a bound. It is enough for a wallet with many owners, for a passkey that the wallet
#: checks in its own code, and for the deployment of a wallet before the question.
WALLET_CALL_GAS = 3_000_000

#: ``(chain_id, {"to": address, "data": "0x…", "gas": "0x…"}) -> "0x…"``: a read-only
#: call on a chain. Pass the three fields on as they are: ``gas`` bounds the call.
EthCall = Callable[[int, dict], str]


@dataclass(frozen=True)
class EvmCaller:
    """The authenticated payer of a verified request."""

    #: The credit key: ``evm:<chain id>:0x<address, lowercase>``.
    payer: str
    chain_id: int
    #: The address on that chain, lowercase.
    address: str
    nonce_ns: int
    #: Whether a contract wallet took the signature as its own. If not, a key made it.
    contract_wallet: bool


def credit_key(chain_id: int, address: str) -> str:
    """The key a service keeps a payer's account under: ``evm:<chain id>:0x<address>``.

    The chain id is the EIP-155 id of the chain the payer paid on (Base is 8453). The
    address is lowercase, without the EIP-55 checksum.
    """
    if isinstance(chain_id, bool) or not isinstance(chain_id, int) or chain_id < 0:
        raise ValueError("the chain id is a non-negative integer")
    raw = address.removeprefix("0x").removeprefix("0X")
    # `bytes.fromhex` skips whitespace: only 40 hex digits make an address.
    if len(raw) != 40 or not all(c in "0123456789abcdefABCDEF" for c in raw):
        raise ValueError("an address is 20 bytes")
    return f"evm:{chain_id}:0x{raw.lower()}"


def parse_credit_key(payer: str) -> tuple[int, str]:
    """The chain id and the lowercase address of a credit key. Only the canonical
    spelling parses: one key, one account."""
    parts = payer.split(":")
    if len(parts) != 3 or parts[0] != "evm" or not parts[1].isascii() or not parts[1].isdigit():
        raise ValueError("a payer is evm:<chain id>:0x<address>")
    chain_id = int(parts[1])
    try:
        canonical = credit_key(chain_id, parts[2])
    except ValueError:
        raise ValueError("a payer is evm:<chain id>:0x<address>") from None
    if canonical != payer:
        raise ValueError("a payer is spelled in lowercase, with no leading zeros in the chain id")
    return chain_id, parts[2]


def build_payload(
    *,
    method: str,
    path: str,
    body: bytes,
    nonce_ns: int,
    payer: str,
    receiver_ss58: str,
) -> bytes:
    """The exact bytes that are signed: the normative ``btauth/1-evm`` payload.

    Newline-joined UTF-8, with no trailing newline: the protocol, the curve, the
    uppercase method, the request target (path plus ``?query`` as sent), the
    lowercase-hex sha256 of the raw body, the decimal nanosecond nonce, the payer's
    credit key and the receiver's ss58. The payer line names the chain, so a
    signature is for one payer on one chain.
    """
    lines = (
        PROTOCOL,
        CURVE,
        method.upper(),
        path,
        hashlib.sha256(body).hexdigest(),
        str(nonce_ns),
        payer,
        receiver_ss58,
    )
    return "\n".join(lines).encode()


def digest(payload: bytes) -> bytes:
    """What a wallet signs for ``payload`` with ``personal_sign`` (EIP-191, version
    0x45): the keccak256 of the prefix, the decimal length and the payload."""
    return keccak(b"\x19Ethereum Signed Message:\n" + str(len(payload)).encode() + payload)


def headers_for(
    *, payer: str, receiver_ss58: str, nonce_ns: int, signature: bytes
) -> dict[str, str]:
    """The headers of a request that ``payer`` signed. For a contract wallet, whose
    signature the wallet's own tooling makes over :func:`digest` of the payload."""
    return {
        HEADER_VERSION: VERSION,
        HEADER_SCHEME: SCHEME,
        HEADER_PAYER: payer,
        HEADER_RECEIVER: receiver_ss58,
        HEADER_NONCE: str(nonce_ns),
        HEADER_SIGNATURE: "0x" + bytes(signature).hex(),
    }


def sign(
    private_key: str,
    *,
    chain_id: int,
    method: str,
    path: str,
    body: bytes = b"",
    receiver_ss58: str,
    nonce_ns: Optional[int] = None,
) -> dict[str, str]:
    """Signs a request with a key; returns the auth headers.

    ``chain_id`` is the chain the key paid on: the credit is for the address on that
    chain. ``path`` is the request target exactly as the client sends it, with the
    query string. Each retry of a request signs a new nonce; ``nonce_ns`` is for
    tests.
    """
    account = Account.from_key(private_key)
    payer = credit_key(chain_id, account.address)
    nonce = time.time_ns() if nonce_ns is None else int(nonce_ns)
    payload = build_payload(
        method=method,
        path=path,
        body=body,
        nonce_ns=nonce,
        payer=payer,
        receiver_ss58=receiver_ss58,
    )
    # `personal_sign`: the wallet prefixes the payload and signs `digest(payload)`.
    signed = Account.sign_message(encode_defunct(primitive=payload), private_key)
    return headers_for(
        payer=payer, receiver_ss58=receiver_ss58, nonce_ns=nonce, signature=bytes(signed.signature)
    )


def _recovers_to(address: str, message_hash: bytes, signature: bytes) -> bool:
    """Whether ``signature`` is the 65 bytes ``r‖s‖v`` of the key behind ``address``."""
    if len(signature) != 65 or signature[64] not in (27, 28):
        return False
    r, s = int.from_bytes(signature[:32], "big"), int.from_bytes(signature[32:64], "big")
    if not 0 < s <= _HALF_ORDER:
        return False
    try:
        recovered = keys.Signature(vrs=(signature[64] - 27, r, s)).recover_public_key_from_msg_hash(
            message_hash
        )
    except (_BadKeySignature, _InvalidKeySignature, ValueError):
        return False
    return recovered.to_canonical_address().hex() == address.removeprefix("0x")


def _wallet_takes(
    eth_call: EthCall,
    chain_id: int,
    address: str,
    message_hash: bytes,
    signature: bytes,
    call_gas: int,
) -> bool:
    """Whether the contract at ``address`` on ``chain_id`` says the signature is its own."""
    question = _IS_VALID_SIGNATURE + abi_encode(["bytes32", "bytes"], [message_hash, signature])
    call = {"to": address, "data": "0x" + question.hex(), "gas": hex(call_gas)}
    try:
        answer = bytes.fromhex(eth_call(chain_id, call).removeprefix("0x"))
    except Exception:
        # No contract there, or it refused: either way it did not take the signature.
        return False
    return len(answer) == 32 and answer[:4] == _ERC1271_MAGIC and not any(answer[4:])


def _undeployed_wallet_takes(
    eth_call: EthCall,
    chain_id: int,
    address: str,
    message_hash: bytes,
    signature: bytes,
    multicall3: str,
    call_gas: int,
) -> bool:
    """The same question for a wallet that may not be deployed yet (EIP-6492).

    The signature carries the factory and the call that deploy the wallet. One
    read-only call runs that deployment and then asks the wallet. Nothing is
    deployed: the chain discards what a read-only call changes. If the wallet is
    deployed already, the factory's call fails or does nothing, and the wallet
    answers as it is.
    """
    try:
        factory, deployment, inner = abi_decode(
            ["address", "bytes", "bytes"], signature[: -len(_ERC6492_SUFFIX)]
        )
    except Exception:
        return False
    question = _IS_VALID_SIGNATURE + abi_encode(["bytes32", "bytes"], [message_hash, inner])
    calls = [(factory, True, deployment), (address, True, question)]
    data = _AGGREGATE3 + abi_encode(["(address,bool,bytes)[]"], [calls])
    call = {"to": multicall3, "data": "0x" + data.hex(), "gas": hex(call_gas)}
    try:
        raw = eth_call(chain_id, call)
        (results,) = abi_decode(["(bool,bytes)[]"], bytes.fromhex(raw.removeprefix("0x")))
    except Exception:
        return False
    if len(results) != 2:
        return False
    answered, answer = results[1]
    return answered and len(answer) == 32 and answer[:4] == _ERC1271_MAGIC and not any(answer[4:])


def verify_signature(
    chain_id: int,
    address: str,
    message_hash: bytes,
    signature: bytes,
    *,
    eth_call: Optional[EthCall] = None,
    multicall3: str = MULTICALL3,
    call_gas: int = WALLET_CALL_GAS,
) -> Optional[str]:
    """Who vouches that ``signature`` over ``message_hash`` is that of ``address`` on
    ``chain_id``: ``"key"``, ``"wallet"``, or ``None`` if the signature is not the
    payer's.

    The order of the checks:

    1. A signature of 65 bytes that recovers to the address is a key's. No chain is
       asked. This is safe for the address of a contract wallet too: nobody holds a
       key for the address of a contract.
    2. A signature that ends with the EIP-6492 suffix is that of a wallet that may
       not be deployed yet: the chain runs the deployment and asks the wallet, in one
       read-only call.
    3. Any other signature is put to the contract at the address (ERC-1271).

    Steps 2 and 3 need ``eth_call``, a read of the payer's chain. Without it they
    fail, and only keys verify. Each asks the chain once, with ``call_gas`` as the gas
    limit of the call: a wallet that needs more does not verify.
    """
    lowered = "0x" + bytes.fromhex(address.removeprefix("0x")).hex()
    if _recovers_to(lowered, message_hash, signature):
        return "key"
    if eth_call is None:
        return None
    if signature.endswith(_ERC6492_SUFFIX):
        taken = _undeployed_wallet_takes(
            eth_call, chain_id, lowered, message_hash, signature, multicall3, call_gas
        )
    else:
        taken = _wallet_takes(eth_call, chain_id, lowered, message_hash, signature, call_gas)
    return "wallet" if taken else None


def verify(
    headers: Mapping[str, str],
    body: bytes,
    *,
    method: str,
    path: str,
    self_hotkey_ss58: str,
    eth_call: Optional[EthCall] = None,
    multicall3: str = MULTICALL3,
    call_gas: int = WALLET_CALL_GAS,
    max_age: float = DEFAULT_MAX_AGE,
    allowed_skew: float = DEFAULT_ALLOWED_SKEW,
    nonce_store: Optional[NonceStore] = None,
    now_ns: Optional[int] = None,
) -> EvmCaller:
    """Authenticates a request of a payer on an EVM chain; returns the
    :class:`EvmCaller` or raises an :class:`~bittensor.http_auth.AuthError`.

    ``body`` is the raw received bytes, and ``method`` and ``path`` come from the
    received request, as for :func:`bittensor.http_auth.verify`. A request must
    name this service as its receiver: there is no unbound form.

    Checks, in order: the shape of the headers (:class:`MalformedAuth`), the
    receiver (:class:`WrongReceiver`), the freshness of the nonce
    (:class:`StaleRequest`), the signature (:class:`BadSignature`) and replay
    (:class:`ReplayedRequest`). The chain is asked only for a signature that is not
    a key's, and only after the cheaper checks passed. The replay store is written
    only after the signature verifies.

    ``eth_call`` reads the payer's chain: give it an endpoint that the service
    trusts, since the answer decides who the caller is. A wallet answers for its
    state now: an owner that the wallet removed no longer signs for it.

    Anyone can send a request that makes the service ask the chain once: the
    request needs no valid signature for that. ``call_gas`` bounds the work of that
    one call. To bound how many there are, refuse a payer without credit before
    this function is called (the payer is in the ``X-Bittensor-Payer`` header), and
    limit the requests of one client.

    A valid signature says who the caller is, not that the caller has credit. Read
    the payer's total on Bittensor (``GammaSpentByPayer``) for that.
    """
    lowered = {key.lower(): value for key, value in headers.items()}
    if lowered.get(HEADER_VERSION.lower()) != VERSION:
        raise MalformedAuth(f"missing or unsupported {HEADER_VERSION} (expected {VERSION!r})")
    if lowered.get(HEADER_SCHEME.lower()) != SCHEME:
        raise MalformedAuth(f"missing or unsupported {HEADER_SCHEME} (expected {SCHEME!r})")
    if HEADER_HOTKEY.lower() in lowered:
        raise MalformedAuth(f"{HEADER_HOTKEY} and {HEADER_PAYER} do not go together")
    payer = lowered.get(HEADER_PAYER.lower())
    if not payer:
        raise MalformedAuth(f"missing {HEADER_PAYER}")
    try:
        chain_id, address = parse_credit_key(payer)
    except ValueError as error:
        raise MalformedAuth(f"{HEADER_PAYER}: {error}") from None
    raw_nonce = lowered.get(HEADER_NONCE.lower())
    # A nanosecond time has 19 digits until the year 2286. A longer one is refused
    # before Python's limit on the digits of an int is reached.
    if (
        raw_nonce is None
        or not raw_nonce.isascii()
        or not raw_nonce.isdigit()
        or len(raw_nonce) > 20
    ):
        raise MalformedAuth(f"{HEADER_NONCE} is not a decimal integer")
    nonce = int(raw_nonce)
    raw_signature = lowered.get(HEADER_SIGNATURE.lower())
    if raw_signature is None:
        raise MalformedAuth(f"missing {HEADER_SIGNATURE}")
    try:
        signature = bytes.fromhex(raw_signature.removeprefix("0x"))
    except ValueError:
        raise MalformedAuth(f"{HEADER_SIGNATURE} is not hex") from None

    receiver = lowered.get(HEADER_RECEIVER.lower())
    if receiver is None:
        raise WrongReceiver(f"missing {HEADER_RECEIVER}")
    if receiver != self_hotkey_ss58:
        raise WrongReceiver("request was signed for a different receiving hotkey")

    now = time.time_ns() if now_ns is None else now_ns
    if now - nonce > max_age * 1e9:
        raise StaleRequest(f"nonce is older than the {max_age:g}s freshness window")
    if nonce - now > allowed_skew * 1e9:
        raise StaleRequest(f"nonce is more than {allowed_skew:g}s in the future")

    store = nonce_store if nonce_store is not None else _default_nonce_store
    # A replay is refused before the chain is asked: it costs the service no call. The
    # store is written only once the signature verifies, below.
    seen = getattr(store, "seen", None)
    if seen is not None and seen(payer, nonce):
        raise ReplayedRequest("this nonce was already accepted from this payer")

    payload = build_payload(
        method=method, path=path, body=body, nonce_ns=nonce, payer=payer, receiver_ss58=receiver
    )
    signer = verify_signature(
        chain_id,
        address,
        digest(payload),
        signature,
        eth_call=eth_call,
        multicall3=multicall3,
        call_gas=call_gas,
    )
    if signer is None:
        raise BadSignature("signature does not verify against the claimed payer")

    retention = getattr(store, "retention", None)
    if retention is not None and max_age + allowed_skew > retention:
        raise ValueError(
            f"nonce store retains entries for {retention:g}s but the freshness window is "
            f"{max_age + allowed_skew:g}s — replays inside the gap would be accepted; "
            "use a store with retention >= max_age + allowed_skew"
        )
    if not store.check_and_store(payer, nonce):
        raise ReplayedRequest("this nonce was already accepted from this payer")

    return EvmCaller(
        payer=payer,
        chain_id=chain_id,
        address=address,
        nonce_ns=nonce,
        contract_wallet=signer == "wallet",
    )


__all__ = [
    "CURVE",
    "HEADER_PAYER",
    "HEADER_SCHEME",
    "MULTICALL3",
    "PROTOCOL",
    "SCHEME",
    "EthCall",
    "EvmCaller",
    "build_payload",
    "credit_key",
    "digest",
    "headers_for",
    "parse_credit_key",
    "sign",
    "verify",
    "verify_signature",
]
