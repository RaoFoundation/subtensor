"""Receiving-address fixtures encoded independently of the native codec."""

import base64
from functools import cache
from hashlib import blake2b

from bittensor.sp_core import HASHED_CRYPTO_TYPES, Keypair, is_off_curve


def descriptor_receiving_address(key) -> str:
    payload = bytes(key.hashed_descriptor)
    version = 2 if payload[0] == 2 else 1
    domain = b"bittensor/ms/v2/receiving" if version == 2 else b"bittensor/hashed/v1/receiving"
    checksum = blake2b(domain + payload, digest_size=32).digest()[:8]
    return "tao_" + base64.urlsafe_b64encode(payload + checksum).decode().rstrip("=")


@cache
def on_curve_seed(start: int, crypto_type: int) -> bytes:
    """Deterministic 32-byte seed whose rotating wallet is on-curve (needs upfront registration).

    Preserves ``bytes([start]) * 32`` when already on-curve and varies only the last byte when
    searching so distinct ``start`` values never collide.
    """
    prefix = bytes([start & 0xFF]) * 31
    if crypto_type not in HASHED_CRYPTO_TYPES:
        return prefix + bytes([start & 0xFF])
    for offset in range(256):
        seed = prefix + bytes([(start ^ offset) & 0xFF])
        kp = Keypair.create_from_seed(seed, crypto_type)
        if not is_off_curve(kp):
            return seed
    raise AssertionError(
        f"could not find on-curve seed for start={start}, crypto_type={crypto_type}"
    )


@cache
def off_curve_seed(start: int, crypto_type: int) -> bytes:
    """Deterministic 32-byte seed whose wallet is off-curve (no upfront registration)."""
    prefix = bytes([start & 0xFF]) * 31
    for offset in range(256):
        seed = prefix + bytes([(start ^ offset) & 0xFF])
        kp = Keypair.create_from_seed(seed, crypto_type)
        if is_off_curve(kp):
            return seed
    raise AssertionError(
        f"could not find off-curve seed for start={start}, crypto_type={crypto_type}"
    )
