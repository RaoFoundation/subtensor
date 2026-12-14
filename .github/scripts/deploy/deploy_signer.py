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


def load_classical_sr25519(env_var: str) -> Keypair:
    seed = os.environ.get(env_var, "").strip()
    if not seed:
        fail(f"{env_var} environment variable is not set")
    try:
        return Keypair.create_from_uri(seed, CRYPTO_SR25519)
    except Exception:
        fail(f"{env_var} is not a valid classical sr25519 seed or URI")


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
    classical_env: str,
    pq_env: str,
    allow_classical_env_for_pq: bool = False,
    classical_keypair: Keypair | None = None,
    account_label: str = "account",
) -> tuple[Any, str]:
    """Select classical sr25519 or bound ML-DSA-44 PQ signing from chain state."""
    try:
        bound = await client.query(storage.PqKeys.PqKeyOf, [account])
    except StorageFunctionNotFound:
        bound = None

    if bound is None:
        signer = classical_keypair or load_classical_sr25519(classical_env)
        if bytes(ss58_decode(signer.ss58_address)) != bytes(ss58_decode(account)):
            fail(
                f"{classical_env} derives {signer.ss58_address}, which does not match "
                f"the {account_label} {account}"
            )
        return signer, f"classical sr25519 ({classical_env})"

    scheme = _bound_pq_scheme(bound, account)
    if scheme != "ml-dsa-44":
        fail(
            f"{account_label} {account} has bound PQ key with scheme {scheme!r}; "
            "expected ml-dsa-44"
        )

    if pq_env in os.environ:
        seed_var = pq_env
        mnemonic = os.environ.get(pq_env, "").strip()
    elif allow_classical_env_for_pq:
        seed_var = classical_env
        mnemonic = os.environ.get(classical_env, "").strip()
    else:
        seed_var = pq_env
        mnemonic = ""

    if not mnemonic:
        fail(f"{seed_var} environment variable is not set")
    try:
        key = bittensor_core.MlDsa44PqMigrationKeypair.from_mnemonic(mnemonic)
    except Exception:
        fail(f"{seed_var} is not a valid mnemonic")

    if public_bytes(bound.get("public", b"")) != bytes(key.public_key):
        fail(f"{seed_var} is not the ML-DSA-44 key bound to the {account_label} {account}")

    return MnemonicPqSigner(key, account), f"ML-DSA-44 PQ ({seed_var})"
