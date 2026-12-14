"""Shared classical-or-PQ signer resolution for release-train deploy scripts."""

import os
import sys
from typing import Any, NoReturn

from bittensor import storage
from bittensor._transport.errors import StorageFunctionNotFound
from bittensor.pq_migration import (
    _PQ_VERSION,
    SUDO_PQ_SCHEMES,
    PqMigrationSigner,
    keypair_class,
    normalize_scheme,
    public_bytes,
    ss58_decode,
)
from bittensor.sp_core import CRYPTO_SR25519, Keypair


class MnemonicPqSigner(PqMigrationSigner):
    """The SDK's PQ signer over an in-memory PQ key bound to `ss58`."""

    def __init__(self, key, ss58: str, scheme: str):
        self.role = "coldkey"
        self.scheme = scheme
        self.crypto_type = _PQ_VERSION[scheme]
        self.is_p384_rolling = self._supports_p384_rolling = False
        self.is_pq_commitment_reveal = False
        self.ss58_address = ss58
        self._unlock_options = {}
        self._wallet = None
        self._signer = key.signer(ss58_decode(ss58))
        self.cached_index = 0


def fail(message: str) -> NoReturn:
    print(message, file=sys.stderr)
    sys.exit(1)


async def _optional_query(client, item: Any, params: list[Any]) -> Any:
    try:
        return await client.query(item, params)
    except StorageFunctionNotFound:
        return None


def _enum_variant_name(value: Any) -> str:
    if isinstance(value, dict):
        value = next(iter(value), "")
    return value if isinstance(value, str) else ""


def _bound_pq_scheme(bound: Any, account: str) -> str:
    if not isinstance(bound, dict):
        fail(f"Unexpected PqKeys.PqKeyOf entry for {account}")
    raw_scheme = _enum_variant_name(bound.get("scheme", ""))
    if not raw_scheme and bound.get("scheme", "") != "":
        fail(f"Unexpected PqKeys.PqKeyOf scheme for {account}")
    return normalize_scheme(raw_scheme)


async def resolve_signer(
    client,
    account: str,
    *,
    seed_env: str,
    account_label: str = "account",
) -> tuple[Any, str]:
    """Select classical sr25519 or bound PQ signing from chain state."""
    bound = await _optional_query(client, storage.PqKeys.PqKeyOf, [account])

    if bound is None:
        commitment = await _optional_query(client, storage.PqKeys.PqCommitmentOf, [account])
        if commitment is not None:
            raw_alg = commitment.get("alg", "") if isinstance(commitment, dict) else ""
            alg = _enum_variant_name(raw_alg)
            detail = f" ({alg})" if alg else ""
            fail(
                f"{account_label} {account} uses a commitment-based PQ authority{detail} "
                "(PqKeys.PqCommitmentOf), which this deploy script does not support"
            )

        migrated = await _optional_query(client, storage.PqKeys.MigratedAccounts, [account])
        if migrated is not None:
            fail(
                f"{account_label} {account} uses a migrated rotating authority "
                "(PqKeys.MigratedAccounts), which this deploy script does not support"
            )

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
    if scheme not in SUDO_PQ_SCHEMES:
        supported = ", ".join(SUDO_PQ_SCHEMES)
        fail(
            f"{account_label} {account} has bound PQ key with unsupported scheme "
            f"{scheme!r}; expected one of {supported}"
        )

    try:
        key = keypair_class(scheme).from_mnemonic(seed)
    except Exception:
        fail(f"{seed_env} is not a valid {scheme} mnemonic")

    if public_bytes(bound.get("public") or b"") != bytes(key.public_key):
        fail(f"{seed_env} is not the {scheme} key bound to the {account_label} {account}")

    return MnemonicPqSigner(key, account, scheme), f"{scheme} PQ ({seed_env})"
