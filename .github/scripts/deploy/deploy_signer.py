"""Shared classical-or-PQ signer resolution for release-train deploy scripts."""

import inspect
import os
import sys
from typing import Any, Awaitable, Callable, NoReturn, Optional

from bittensor import constants, storage
from bittensor._transport.errors import StorageFunctionNotFound, SubstrateRequestException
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

# Match @polkadot/api-derive tx/signingInfo defaults and Result.js status handling.
_FALLBACK_MAX_HASH_COUNT = 250
_FALLBACK_PERIOD_MS = 6_000
_MAX_FINALITY_LAG = 5
_MORTAL_PERIOD_MS = 5 * 60 * 1000
_FATAL_WATCH_STATUSES = ("usurped", "finalitytimeout", "dropped", "invalid")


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


async def state_nonce(client, address: str) -> int:
    """Return the account's on-chain state nonce from System.Account."""
    account = await client.query(storage.System.Account, [address])
    return int((account or {}).get("nonce") or 0)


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
    classical_signer: Any = None,
) -> tuple[Any, str]:
    """Select classical sr25519 or bound PQ signing from chain state.

    ``classical_signer``, when given, is the sr25519 keypair to use instead of
    deriving one from the seed with ``Keypair.create_from_uri``.
    """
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
        if classical_signer is not None:
            signer = classical_signer
        else:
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


async def _polkadotjs_mortal_era(client) -> dict[str, Any]:
    """Compute mortal length and checkpoint header matching PolkadotJS signingInfo."""
    expected = await client.constant(("Babe", "ExpectedBlockTime"))
    slot = await client.constant(constants.Aura.SlotDuration)
    minimum = await client.constant(constants.Timestamp.MinimumPeriod)
    raw_period = (
        expected
        if expected is not None
        else (slot if slot is not None else (int(minimum) * 2 if minimum is not None else None))
    )
    block_period_ms = (
        int(raw_period) if raw_period is not None and int(raw_period) > 0 else _FALLBACK_PERIOD_MS
    )

    raw_hash_count = await client.constant(constants.System.BlockHashCount)
    hash_count = (
        int(raw_hash_count)
        if raw_hash_count is not None and int(raw_hash_count) > 0
        else _FALLBACK_MAX_HASH_COUNT
    )
    mortal_length = min(hash_count, (_MORTAL_PERIOD_MS // block_period_ms) + _MAX_FINALITY_LAG)

    session = client._substrate.raw._session
    best = await session.request("chain_getHeader", [])
    parent_hash = best.get("parentHash") if isinstance(best, dict) else None
    current_hdr = None
    current_hash = None
    if (
        isinstance(parent_hash, str)
        and parent_hash.startswith("0x")
        and any(c != "0" for c in parent_hash[2:])
    ):
        try:
            parent_hdr = await session.request("chain_getHeader", [parent_hash])
        except Exception:
            parent_hdr = None
        if isinstance(parent_hdr, dict):
            current_hdr = parent_hdr
            current_hash = parent_hash
    if current_hdr is None:
        current_hdr = best
    current_num = int(current_hdr["number"], 16)
    if current_hash is None:
        current_hash = await session.request("chain_getBlockHash", [current_num])

    finalized_num = None
    finalized_hash = None
    try:
        fin_hash = await session.request("chain_getFinalizedHead", [])
        fin_hdr = await session.request("chain_getHeader", [fin_hash]) if fin_hash else None
        if isinstance(fin_hdr, dict):
            finalized_num = int(fin_hdr["number"], 16)
            finalized_hash = fin_hash
    except Exception:
        finalized_num = None
        finalized_hash = None

    if (
        finalized_hash is None
        or finalized_num is None
        or (current_num - finalized_num) > _MAX_FINALITY_LAG
    ):
        checkpoint_num, checkpoint_hash = current_num, current_hash
    else:
        checkpoint_num, checkpoint_hash = finalized_num, finalized_hash

    return {
        "period": mortal_length,
        "current": checkpoint_num,
        "birth_hash": checkpoint_hash,
    }


async def submit_and_watch(
    client,
    call: Any,
    signer: Any,
    *,
    on_in_block: Optional[Callable[[str, str], Awaitable[None] | None]] = None,
) -> str:
    """Submit ``call`` with PolkadotJS mortality, run ``on_in_block`` on inclusion, wait finality."""
    composed = await client.compose(call)
    raw = client._substrate.raw
    era = await _polkadotjs_mortal_era(client)
    nonce = await state_nonce(client, signer.ss58_address)
    extrinsic = await raw.create_signed_extrinsic(composed, signer, era=era, nonce=nonce)
    try:
        subscription = await raw._session.subscribe(
            "author_submitAndWatchExtrinsic",
            [extrinsic.data_hex],
            "author_unwatchExtrinsic",
        )
    except SubstrateRequestException as error:
        fail(f"Transaction failed with error: {error}")

    finalized_hash: Optional[str] = None
    try:
        async for update in subscription:
            status = update["result"]
            print(f"Current status is {status}", flush=True)

            normalized = (
                {status.lower(): None}
                if isinstance(status, str)
                else {str(key).lower(): value for key, value in status.items()}
            )

            if any(fatal in normalized for fatal in _FATAL_WATCH_STATUSES):
                fail(f"Transaction failed with error: {status}")

            if "retracted" in normalized:
                print(
                    f"Warning: extrinsic retracted from block {normalized['retracted']}; "
                    "continuing to watch",
                    file=sys.stderr,
                    flush=True,
                )
                continue

            if "inblock" in normalized:
                if on_in_block is not None:
                    maybe_coro = on_in_block(normalized["inblock"], extrinsic.extrinsic_hash)
                    if inspect.isawaitable(maybe_coro):
                        await maybe_coro
                continue

            if "finalized" in normalized:
                finalized_hash = normalized["finalized"]
                break
    finally:
        await subscription.unsubscribe()

    if finalized_hash is None:
        fail(f"Extrinsic watch for {extrinsic.extrinsic_hash} ended without reaching finalization")

    return finalized_hash
