"""Shared classical-or-PQ signer resolution for release-train deploy scripts."""

import inspect
import os
import sys
from typing import Any, Awaitable, Callable, NoReturn, Optional

from bittensor import storage
from bittensor._transport.errors import StorageFunctionNotFound, SubstrateRequestException
from bittensor._transport.extrinsics import watch_status_block
from bittensor.pq_migration import (
    _PQ_VERSION,
    SUDO_PQ_SCHEMES,
    PqMigrationSigner,
    keypair_class,
    normalize_scheme,
    public_bytes,
    ss58_decode,
)
from bittensor.settings import DEFAULT_ERA_PERIOD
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


def require_seed(seed_env: str) -> str:
    seed = os.environ.get(seed_env, "").strip()
    if not seed:
        fail(f"{seed_env} environment variable is not set")
    return seed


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

    seed = require_seed(seed_env)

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


async def submit_and_watch(
    client,
    call: Any,
    signer: Any,
    *,
    period: int = DEFAULT_ERA_PERIOD,
    on_in_block: Optional[Callable[[Any, Any], Awaitable[None] | None]] = None,
):
    """Submit ``call``, run ``on_in_block`` on inclusion, and wait for finalization."""
    composed = await client.compose(call)
    substrate = client._substrate
    raw = substrate.raw
    extrinsic = await raw.create_signed_extrinsic(
        composed,
        signer,
        era={"period": period},
    )
    try:
        subscription = await raw._session.subscribe(
            "author_submitAndWatchExtrinsic",
            [extrinsic.data_hex],
            "author_unwatchExtrinsic",
        )
    except SubstrateRequestException as error:
        fail(f"Transaction failed with error: {error}")

    in_block_seen = False
    finalized_hash: Optional[str] = None
    try:
        async for update in subscription:
            status = update["result"]
            print(f"Current status is {status}", flush=True)

            try:
                finalized_hit = watch_status_block(
                    status, wait_for_inclusion=False, wait_for_finalization=True
                )
            except SubstrateRequestException as error:
                fail(f"Transaction failed with error: {error}")

            if finalized_hit is not None:
                finalized_hash = finalized_hit[0]
                break

            if not in_block_seen:
                in_block_hit = watch_status_block(
                    status, wait_for_inclusion=True, wait_for_finalization=False
                )
                if in_block_hit is not None:
                    in_block_hash = in_block_hit[0]
                    in_report = await raw.resolve_extrinsic(
                        extrinsic.extrinsic_hash, in_block_hash, finalized=False
                    )
                    in_result = substrate._result_from_report(in_report, True)
                    if not in_result.success:
                        fail(f"Transaction failed with error: {in_result.message}")
                    if on_in_block is not None:
                        maybe_coro = on_in_block(in_result, in_report)
                        if inspect.isawaitable(maybe_coro):
                            await maybe_coro
                    in_block_seen = True
    finally:
        await subscription.unsubscribe()

    if finalized_hash is None:
        fail(f"Extrinsic watch for {extrinsic.extrinsic_hash} ended without reaching finalization")

    final_report = await raw.resolve_extrinsic(
        extrinsic.extrinsic_hash, finalized_hash, finalized=True
    )
    final_result = substrate._result_from_report(final_report, True)
    if not final_result.success:
        fail(f"Transaction failed with error: {final_result.message}")
    if not in_block_seen and on_in_block is not None:
        maybe_coro = on_in_block(final_result, final_report)
        if inspect.isawaitable(maybe_coro):
            await maybe_coro
    return final_result, final_report
