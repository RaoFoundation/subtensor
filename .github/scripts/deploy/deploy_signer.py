"""Shared classical-or-PQ signer resolution for release-train deploy scripts."""

import os
import sys
from typing import Any, NoReturn

import bittensor_core
from bittensor import storage
from bittensor._transport.errors import StorageFunctionNotFound
from bittensor.pq_migration import PqMigrationSigner, normalize_scheme, public_bytes, ss58_decode
from bittensor.sp_core import CRYPTO_SR25519, Keypair


class MnemonicPqSigner(PqMigrationSigner):
    """The SDK's PQ signer over an in-memory ML-DSA-44 key bound to `ss58`."""

    def __init__(self, key, ss58: str):
        self.role = "coldkey"
        self.scheme = "ml-dsa-44"
        self.crypto_type = 8
        self.is_p384_rolling = self._supports_p384_rolling = False
        self.ss58_address = ss58
        self._unlock_options = {}
        self._wallet = None
        self._signer = key.signer(ss58_decode(ss58))
        self.cached_index = 0


def fail(message: str) -> NoReturn:
    print(message, file=sys.stderr)
    sys.exit(1)


def _bound_pq_scheme(bound: Any, account: str) -> str:
    if not isinstance(bound, dict):
        fail(f"Unexpected PqKeys.PqKeyOf entry for {account}")
    raw_scheme = bound.get("scheme", "")
    if isinstance(raw_scheme, dict):
        raw_scheme = next(iter(raw_scheme), "")
    return normalize_scheme(raw_scheme)


async def resolve_signer(
    client,
    account: str,
    *,
    seed_env: str,
    account_label: str = "account",
) -> tuple[Any, str]:
    """Select classical sr25519 or bound ML-DSA-44 PQ signing from chain state."""
    try:
        bound = await client.query(storage.PqKeys.PqKeyOf, [account])
    except StorageFunctionNotFound:
        bound = None

    seed = os.environ.get(seed_env, "").strip()
    if not seed:
        fail(f"{seed_env} environment variable is not set")

    if bound is None:
        try:
            signer = Keypair.create_from_uri(seed, CRYPTO_SR25519)
        except Exception:
            fail(f"{seed_env} is not a valid classical sr25519 seed or URI")
        if bytes(ss58_decode(signer.ss58_address)) != bytes(ss58_decode(account)):
            fail(f"{seed_env} does not derive the {account_label} {account}")
        return signer, f"classical sr25519 ({seed_env})"

    scheme = _bound_pq_scheme(bound, account)
    if scheme != "ml-dsa-44":
        fail(
            f"{account_label} {account} has bound PQ key with scheme {scheme!r}; "
            "expected ml-dsa-44"
        )

    try:
        key = bittensor_core.MlDsa44PqMigrationKeypair.from_mnemonic(seed)
    except Exception:
        fail(f"{seed_env} is not a valid mnemonic")

    if public_bytes(bound.get("public", b"")) != bytes(key.public_key):
        fail(f"{seed_env} is not the ML-DSA-44 key bound to the {account_label} {account}")

    return MnemonicPqSigner(key, account), f"ML-DSA-44 PQ ({seed_env})"
