"""``SubstrateConnection``: the transport's public facade.

This is the complete surface the SDK consumes — everything else in the package
is an implementation detail behind it. Values in and out are plain Python
(ints, strings, dicts, bytes) or the typed shapes in :mod:`contract`; the one
opaque object is the composed call, which callers pass around without
inspecting.
"""

from __future__ import annotations

import asyncio
import logging
from contextlib import suppress
from contextvars import ContextVar
from dataclasses import replace
from functools import partial
from hashlib import blake2b
from itertools import islice
from typing import Any, AsyncIterator, Awaitable, Callable, Optional, TypeVar

from .._policy import evaluate_policy
from ..mldsa import supports_fixed_profile
from ..sp_core import (
    CRYPTO_ECDSA,
    ECDSA_SIGNATURE_LEN,
    FALCON_CRYPTO_TYPES,
    PQ_CRYPTO_TYPES,
    PQ_PROFILES,
    is_hashed_account_key,
    is_stateless_pq,
    pq_lengths,
    rejects_legacy_public_keys,
)
from ..sp_core import ss58_decode as _ss58_decode_bytes
from .codec import is_valid_ss58_address as _is_valid_ss58_address
from .codec import multisig_account as _multisig_account
from .codec import ss58_decode as _ss58_decode
from .codec import ss58_encode as _ss58_encode
from .const import SS58_FORMAT


from .contract import (
    BlockData,
    HashedSigningSnapshot,
    InclusionReport,
    MetadataIR,
    MultisigAccount,
    SignedExtrinsic,
    UnsignedExtrinsic,
)
from .errors import (
    BlockNotFound,
    ExtrinsicNotFound,
    ExtrinsicSubmissionRejected,
    MaxRetriesExceeded,
    RpcPolicyRejection,
    StorageFunctionNotFound,
    SubstrateRequestException,
)
from .extrinsics import (
    IMMORTAL,
    FinalizedNonceEvidence,
    NonceCache,
    NonceInclusion,
    hashed_proof_length,
    resolve_outcome,
    shielded_ciphertext_size,
    watch_status_block,
)
from .extrinsics import attach_signature as _attach_signature
from .extrinsics import create_signed_extrinsic as _sign_and_assemble
from .extrinsics import prepare_extrinsic as _prepare_extrinsic
from .lru import LRUCache
from .protocols import Keypair
from .rpc import RpcSession
from .runtime import RuntimeManager
from .runtime_api import call_runtime_api, decode_runtime_api_result
from .storage import decode_map_pairs, decode_storage_value, decode_storage_values


def _nonzero_mldsa65(record: Any) -> bool:
    if not isinstance(record, dict):
        return False
    alg = record.get("alg")
    if isinstance(alg, dict):
        alg = next(iter(alg), None)
    if alg not in ("MlDsa65", "mlDsa65"):
        return False
    value = record.get("hash")
    if value is None:
        return False
    digest = bytes.fromhex(value.removeprefix("0x")) if isinstance(value, str) else bytes(value)
    return bool(digest) and digest != bytes(32)

logger = logging.getLogger("bittensor.transport")

# How long a probed finalized-head height is trusted (one mainnet block).
_FINALIZED_TTL = 12.0

_SubmissionResult = TypeVar("_SubmissionResult")


async def _submit_once(
    submit: Callable[[], Awaitable[_SubmissionResult]],
) -> _SubmissionResult:
    """Classify definite initial rejection without repeating a submission.

    Once a watch is accepted, its updates and failures are outside this
    rejection boundary.
    """
    try:
        return await submit()
    except (MaxRetriesExceeded, RpcPolicyRejection):
        raise
    except SubstrateRequestException as error:
        rpc_error = (error.payload or {}).get("error", {})
        # Initial author RPC errors for bad format/verification, invalid
        # transactions, insufficient replacement priority, or bad arguments
        # establish rejection. Watch failures and AlreadyImported do not.
        if isinstance(rpc_error, dict) and rpc_error.get("code") in (
            1001,
            1002,
            1010,
            1014,
            -32602,
        ):
            raise ExtrinsicSubmissionRejected(error.payload or str(error)) from error
        raise


class _SigningRuntimeMismatch(ValueError):
    pass


def _require_spec_version(codec, expected: Optional[int]) -> None:
    if expected is not None and codec.spec_version != expected:
        raise _SigningRuntimeMismatch(
            f"Signing runtime specVersion {codec.spec_version} differs from reviewed {expected}; "
            "regenerate and review the proposal"
        )


class _PqQuoteKeypair:
    """Non-mutating public-only proxy for quoting PQ migration signature sizes."""

    is_pq_migration = True
    is_p384_rolling = False
    is_p384_transition = False

    def __init__(self, keypair: Any, *, crypto_type: int, reveal: bool):
        self.ss58_address = keypair.ss58_address
        raw_pub = getattr(keypair, "public_key", None)
        self.public_key = (
            bytes(raw_pub)
            if raw_pub is not None
            else bytes(_ss58_decode_bytes(keypair.ss58_address))
        )
        self.crypto_type = crypto_type
        self.is_pq_commitment_reveal = reveal
        self.is_p384_rolling = crypto_type in (4, 7)
        self.is_p384_transition = crypto_type == 7
        self.scheme = getattr(keypair, "scheme", "ml-dsa-65")


def _fee_placeholder_signature(keypair: Any) -> bytes:
    """Build a valid-shape dummy signature/proof matching the signer's wire size."""
    if is_hashed_account_key(keypair):
        return bytes(64)
    if getattr(keypair, "is_pq_migration", False):
        if (
            getattr(keypair, "is_p384_transition", False)
            or getattr(keypair, "crypto_type", None) == 7
        ):
            return bytes(49 + 96 + 1 + 32)
        if getattr(keypair, "is_p384_rolling", False) or getattr(keypair, "crypto_type", None) == 4:
            return bytes(49 + 96 + 32)
        raw_pub = getattr(keypair, "public_key", None)
        account = (
            bytes(raw_pub)
            if raw_pub is not None
            else bytes(_ss58_decode_bytes(keypair.ss58_address))
        )
        if (
            getattr(keypair, "is_pq_commitment_reveal", False)
            or getattr(keypair, "crypto_type", None) == 5
        ):
            # Valid SCALE: signer(32) || compact(1952) || pubkey(1952) || compact(3309) || sig(3309)
            return (
                account
                + ((1952 << 2) | 1).to_bytes(2, "little")
                + bytes(1952)
                + ((3309 << 2) | 1).to_bytes(2, "little")
                + bytes(3309)
            )
        if getattr(keypair, "crypto_type", None) == 3:
            return account + bytes(3309)
        if getattr(keypair, "crypto_type", None) == 6:
            return account + bytes(7856)
        if getattr(keypair, "crypto_type", None) == 8:
            return account + bytes(2420)
        raise ValueError("unsupported PQ migration signature variant for fee estimation")
    if getattr(keypair, "crypto_type", None) == CRYPTO_ECDSA:
        return bytes(ECDSA_SIGNATURE_LEN)
    return bytes(64)


class QueryMapResult:
    """Decoded (key, value) pairs of a storage map, paginating transparently.

    Iterate with ``async for``; more pages are fetched on demand. ``records``
    holds only the pages loaded so far.
    """

    def __init__(
        self,
        connection: "SubstrateConnection",
        *,
        module: str,
        storage_function: str,
        params: list,
        block_hash: Optional[str],
        records: list[tuple[Any, Any]],
        last_key: Optional[str],
        page_size: int,
        max_results: Optional[int],
        ignore_decoding_errors: bool,
        exhausted: bool,
    ):
        self.records = records
        self._connection = connection
        self._module = module
        self._storage_function = storage_function
        self._params = params
        self._block_hash = block_hash
        self._last_key = last_key
        self._page_size = page_size
        self._max_results = max_results
        self._ignore_decoding_errors = ignore_decoding_errors
        self._exhausted = exhausted
        self._index = 0

    def __aiter__(self) -> AsyncIterator[tuple[Any, Any]]:
        return self

    async def __anext__(self) -> tuple[Any, Any]:
        if self._max_results is not None and self._index >= self._max_results:
            raise StopAsyncIteration
        if self._index >= len(self.records):
            if self._exhausted:
                raise StopAsyncIteration
            more = await self._connection._query_map_page(
                self._module,
                self._storage_function,
                self._params,
                block_hash=self._block_hash,
                page_size=self._page_size,
                start_key=self._last_key,
                ignore_decoding_errors=self._ignore_decoding_errors,
            )
            pairs, self._last_key, self._exhausted = more
            if not pairs:
                raise StopAsyncIteration
            self.records.extend(pairs)
        item = self.records[self._index]
        self._index += 1
        return item


_SUDO_CALL_CONTEXT: ContextVar[Any] = ContextVar("_sudo_call_context", default=None)


class SubstrateConnection:
    def __init__(
        self,
        url: str,
        *,
        ss58_format: int = SS58_FORMAT,
        fallback_urls: Optional[list[str]] = None,
        retry_forever: bool = False,
        max_retries: int = 5,
        response_timeout: float = 60.0,
        connect_factory=None,
    ):
        """One connection to one chain endpoint (pool)."""
        self.url = url
        self.ss58_format = ss58_format
        self._session = RpcSession(
            url,
            fallback_urls=fallback_urls,
            retry_forever=retry_forever,
            max_retries=max_retries,
            response_timeout=response_timeout,
            connect_factory=connect_factory,
        )
        self._runtimes = RuntimeManager(self._session, ss58_format=ss58_format)
        self._nonces = NonceCache(
            self._session,
            self._finalized_account_state,
            self.get_finalized_block_number,
            self._finalized_inclusion_nonce,
        )
        self._block_hash_by_number: LRUCache = LRUCache(max_size=512)
        self._block_number_by_hash: LRUCache = LRUCache(max_size=512)
        # Finalized height, re-probed at most every _FINALIZED_TTL seconds;
        # gates the number->hash cache so a reorg can't serve stale fork hashes.
        self._finalized_height = -1
        self._finalized_checked_at = float("-inf")

    # -- lifecycle ---------------------------------------------------------------

    async def initialize(self) -> None:
        await self._session.connect()
        # Warm the head codec: every subsequent call needs it, and doing it
        # here surfaces connection/metadata problems at connect time.
        await self._runtimes.codec_at(None)

    async def close(self) -> None:
        await self._session.close()

    async def __aenter__(self) -> "SubstrateConnection":
        await self.initialize()
        return self

    async def __aexit__(self, *_exc) -> None:
        await self.close()

    @property
    def current_endpoint(self) -> str:
        return self._session.url

    # -- chain / block identity ---------------------------------------------------

    async def genesis_hash(self) -> str:
        return await self._runtimes.genesis_hash()

    async def runtime_spec_version(self, block_hash: Optional[str] = None) -> int:
        """The runtime's ``spec_version`` at the chain head, or in the state of ``block_hash``.

        The chain-head case is served from the head codec, which re-validates against
        ``state_getRuntimeVersion`` on a short TTL — so a runtime upgrade
        mid-session is reflected within about a block.

        With a block hash this is the runtime that the state of that block holds: the
        runtime that executes the next block. Use it when a rule that depends on the
        runtime version must match other state read at the same block.
        """
        if block_hash is None:
            return (await self._runtimes.codec_at(None)).spec_version
        runtime_info = await self._session.request("state_getRuntimeVersion", [block_hash])
        if runtime_info is None:
            raise SubstrateRequestException(f"No runtime information for block '{block_hash}'")
        return int(runtime_info["specVersion"])

    async def get_chain_head(self) -> str:
        return await self._session.request("chain_getHead", [])

    async def get_chain_finalised_head(self) -> str:
        return await self._session.request("chain_getFinalizedHead", [])

    async def get_finalized_block_number(self) -> int:
        finalized = await self.get_chain_finalised_head()
        if not finalized:
            raise SubstrateRequestException("could not resolve finalized block")
        return await self.get_block_number(finalized)

    async def get_block_hash(self, block_id: Optional[int]) -> str:
        if block_id is None:
            return await self.get_chain_head()
        cached = self._block_hash_by_number.get(block_id)
        if cached is not None:
            return cached
        # Only finalized number->hash mappings are cached: a hash above the
        # finalized head can still be reorged away. Finality is read first so a
        # block finalized after the lookup cannot cache the fork it replaced.
        finalized = await self._known_finalized_height()
        block_hash = await self._session.request("chain_getBlockHash", [block_id])
        if block_hash is None:
            raise BlockNotFound(f"no block at height {block_id}")
        if block_id <= finalized:
            self._block_hash_by_number.set(block_id, block_hash)
            self._block_number_by_hash.set(block_hash, block_id)
        return block_hash

    async def _known_finalized_height(self) -> int:
        """The finalized head height, cached for ``_FINALIZED_TTL`` seconds.

        A stale (lower) value is safe: it only makes the block-hash cache skip
        recently finalized blocks.
        """
        now = asyncio.get_running_loop().time()
        if now - self._finalized_checked_at >= _FINALIZED_TTL:
            head = await self.get_chain_finalised_head()
            header = await self._session.request("chain_getHeader", [head])
            if header is not None:
                self._finalized_height = int(header["number"], 16)
                self._finalized_checked_at = now
        return self._finalized_height

    async def get_block_number(self, block_hash: Optional[str] = None) -> int:
        if block_hash is not None:
            cached = self._block_number_by_hash.get(block_hash)
            if cached is not None:
                return cached
        header = await self._session.request("chain_getHeader", [block_hash])
        if header is None:
            raise BlockNotFound(f"no header for {block_hash}")
        number = int(header["number"], 16)
        if block_hash is not None:
            # Not number->hash: the hash may be on a fork.
            self._block_number_by_hash.set(block_hash, number)
        return number

    # -- storage reads -----------------------------------------------------------------

    async def query(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> Any:
        """One storage item, decoded to a plain value (misses follow the item's
        Default/Option semantics)."""
        codec = await self._runtimes.codec_at(block_hash)
        entry = codec.storage_entry(module, storage_function)
        params = params or []
        if len(params) != len(entry.param_types):
            raise ValueError(
                f"Storage function requires {len(entry.param_types)} parameters, "
                f"{len(params)} given"
            )
        key = codec.storage_key(entry, params)
        raw = await self._session.request("state_getStorageAt", ["0x" + key.hex(), block_hash])
        raw_bytes = bytes.fromhex(raw[2:]) if raw is not None else None
        return decode_storage_value(codec, entry, raw_bytes)

    async def query_batch(
        self,
        module: str,
        storage_function: str,
        params_list: list[list],
        block_hash: Optional[str] = None,
    ) -> list[Any]:
        """The same storage item for many keys in one RPC; results in input order."""
        if not params_list:
            return []
        if block_hash is None:
            block_hash = await self.get_chain_head()
        codec = await self._runtimes.codec_at(block_hash)
        entry = codec.storage_entry(module, storage_function)
        keys = codec.storage_key_batch(entry, params_list)
        key_hexes = ["0x" + key.hex() for key in keys]
        response = await self._session.request("state_queryStorageAt", [key_hexes, block_hash])
        by_key: dict[str, Optional[bytes]] = {}
        for group in response or []:
            for key_hex, value_hex in group["changes"]:
                by_key[key_hex] = bytes.fromhex(value_hex[2:]) if value_hex is not None else None
        raws = [by_key.get(key_hex) for key_hex in key_hexes]
        return decode_storage_values(codec, entry, raws)

    async def storage_exists(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> bool:
        """Check an exact storage key, distinguishing absence from a stored default."""
        codec = await self._runtimes.codec_at(block_hash)
        entry = codec.storage_entry(module, storage_function)
        params = params or []
        if len(params) != len(entry.param_types):
            raise ValueError(
                f"Storage function requires {len(entry.param_types)} parameters, "
                f"{len(params)} given"
            )
        key = codec.storage_key(entry, params)
        value_hash = await self._session.request(
            "state_getStorageHash", ["0x" + key.hex(), block_hash]
        )
        return value_hash is not None

    async def map_has_entries(
        self,
        module: str,
        storage_function: str,
        params: list,
        block_hash: Optional[str] = None,
    ) -> bool:
        """Probe one map key without downloading or decoding its value."""
        block_hash = block_hash or await self.get_chain_head()
        codec = await self._runtimes.codec_at(block_hash)
        entry = codec.storage_entry(module, storage_function)
        if not entry.param_types or len(params) >= len(entry.param_types):
            raise ValueError("map prefix must leave at least one key unspecified")
        prefix = "0x" + codec.storage_key(entry, params).hex()
        keys = await self._session.request("state_getKeysPaged", [prefix, 1, prefix, block_hash])
        return bool(keys)

    async def query_map(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
        *,
        page_size: int = 100,
        max_results: Optional[int] = None,
        ignore_decoding_errors: bool = False,
    ) -> QueryMapResult:
        """All (key, value) pairs of a storage map, paginated behind an async iterator."""
        params = params or []
        if max_results is not None and max_results < page_size:
            page_size = max_results
        pairs, last_key, exhausted = await self._query_map_page(
            module,
            storage_function,
            params,
            block_hash=block_hash,
            page_size=page_size,
            start_key=None,
            ignore_decoding_errors=ignore_decoding_errors,
        )
        return QueryMapResult(
            self,
            module=module,
            storage_function=storage_function,
            params=params,
            block_hash=block_hash,
            records=pairs,
            last_key=last_key,
            page_size=page_size,
            max_results=max_results,
            ignore_decoding_errors=ignore_decoding_errors,
            exhausted=exhausted,
        )

    async def _query_map_page(
        self,
        module: str,
        storage_function: str,
        params: list,
        *,
        block_hash: Optional[str],
        page_size: int,
        start_key: Optional[str],
        ignore_decoding_errors: bool,
    ) -> tuple[list[tuple[Any, Any]], Optional[str], bool]:
        """One page of a map query: (pairs, last_raw_key, exhausted)."""
        if block_hash is None:
            # Pin the head so keys and values are read at the same block; a
            # key deleted between the two RPCs would otherwise come back as a
            # None value.
            block_hash = await self.get_chain_head()
        codec = await self._runtimes.codec_at(block_hash)
        entry = codec.storage_entry(module, storage_function)
        if len(entry.param_types) == 0:
            raise ValueError("Given storage function is not a map")
        if len(params) > len(entry.param_types) - 1:
            raise ValueError(
                f"Storage function map can accept max {len(entry.param_types) - 1} "
                f"parameters, {len(params)} given"
            )
        prefix_hex = "0x" + codec.storage_key(entry, params).hex()
        keys = await self._session.request(
            "state_getKeysPaged", [prefix_hex, page_size, start_key or prefix_hex, block_hash]
        )
        keys = keys or []
        if not keys:
            return [], start_key, True
        response = await self._session.request("state_queryStorageAt", [keys, block_hash])
        changes: list[tuple[str, Optional[str]]] = []
        for group in response or []:
            changes.extend(group["changes"])
        pairs = decode_map_pairs(
            codec,
            entry,
            params,
            changes,
            ignore_decoding_errors=ignore_decoding_errors,
        )
        return pairs, keys[-1], len(keys) < page_size

    # -- runtime API / constants -----------------------------------------------------------

    async def runtime_call(
        self,
        api: str,
        method: str,
        params: Optional[list | dict] = None,
        block_hash: Optional[str] = None,
    ) -> Any:
        codec = await self._runtimes.codec_at(block_hash)
        return await call_runtime_api(self._session, codec, api, method, params, block_hash)

    async def get_constant(self, module: str, name: str, block_hash: Optional[str] = None) -> Any:
        codec = await self._runtimes.codec_at(block_hash)
        return codec.constant(module, name)

    # -- blocks and events ---------------------------------------------------------------------

    async def get_block(
        self,
        block_hash: Optional[str] = None,
        block_number: Optional[int] = None,
        *,
        ignore_decoding_errors: bool = False,
    ) -> Optional[BlockData]:
        """One block's header and decoded extrinsics."""
        if block_hash is not None and block_number is not None:
            raise ValueError("Provide either block_hash or block_number, not both")
        if block_number is not None:
            try:
                block_hash = await self.get_block_hash(block_number)
            except BlockNotFound:
                return None
        if block_hash is None:
            block_hash = await self.get_chain_head()
        raw = await self._session.request("chain_getBlock", [block_hash])
        if raw is None:
            return None
        codec = await self._runtimes.codec_at(block_hash)
        block = raw["block"]
        header = dict(block["header"])
        header["number"] = int(header["number"], 16)
        header["hash"] = block_hash
        extrinsics: list[Optional[dict]] = []
        for extrinsic_hex in block.get("extrinsics") or []:
            try:
                extrinsics.append(codec.decode_extrinsic(extrinsic_hex))
            except Exception:
                if not ignore_decoding_errors:
                    raise
                extrinsics.append(None)
        return BlockData(header=header, extrinsics=extrinsics)

    async def get_events(self, block_hash: Optional[str] = None) -> list[dict]:
        """Decoded ``System.Events`` records for a block."""
        events = await self.query("System", "Events", [], block_hash=block_hash)
        return list(events or [])

    async def subscribe_heads(self, *, finalized: bool = False) -> AsyncIterator[dict]:
        """Stream decoded block headers (``number`` as int) as they are produced.

        The iterator ends only by the caller breaking out (which unsubscribes)
        or raises if the connection drops mid-subscription.
        """
        prefix = "Finalized" if finalized else "New"
        subscription = await self._session.subscribe(
            f"chain_subscribe{prefix}Heads", [], f"chain_unsubscribe{prefix}Heads"
        )
        try:
            async for update in subscription:
                header = dict(update["result"])
                header["number"] = int(header["number"], 16)
                yield header
        finally:
            await subscription.unsubscribe()

    # -- extrinsics --------------------------------------------------------------------------------

    async def compose_call(
        self,
        call_module: str,
        call_function: str,
        call_params: Optional[dict] = None,
        block_hash: Optional[str] = None,
    ) -> Any:
        codec = await self._runtimes.codec_at(block_hash)
        return codec.compose_call(call_module, call_function, call_params or {})

    async def decode_call(self, call_data: bytes | str, block_hash: Optional[str] = None) -> Any:
        """Decode raw call bytes into a plain call dict (module/function/args)."""
        if isinstance(call_data, str):
            call_data = bytes.fromhex(call_data.removeprefix("0x"))
        codec = await self._runtimes.codec_at(block_hash)
        return codec.decode_call(call_data)

    async def decode_scale(
        self, type_string: str, data: bytes | str, block_hash: Optional[str] = None
    ) -> Any:
        """Decode arbitrary SCALE bytes (or 0x-hex) as ``type_string``."""
        if isinstance(data, str):
            data = bytes.fromhex(data.removeprefix("0x"))
        codec = await self._runtimes.codec_at(block_hash)
        return codec.decode(type_string, bytes(data))

    async def decode_commitment_registration(
        self, data: bytes | str, block_hash: Optional[str] = None
    ) -> Any:
        """Decode the runtime API's opaque channel-commitment registration bytes."""
        if isinstance(data, str):
            data = bytes.fromhex(data.removeprefix("0x"))
        codec = await self._runtimes.codec_at(block_hash)
        entry = codec.storage_entry("Commitments", "ChannelCommitmentOf")
        return codec.decode(entry.value_type, bytes(data))

    async def _normalize_era(self, era: Optional[dict | str]) -> tuple[dict | str, str]:
        """(normalized era, era block hash): immortal anchors at genesis, a
        mortal era without ``current`` anchors at the finalized head."""
        if not era:
            era = IMMORTAL
        if era == IMMORTAL:
            return era, await self.genesis_hash()
        if isinstance(era, dict):
            era = dict(era)
            if "current" not in era and "phase" not in era:
                era["current"] = await self.get_finalized_block_number()
            if birth_hash := era.pop("birth_hash", None):
                return era, birth_hash
            codec = await self._runtimes.codec_at(None)
            birth = codec.era_birth(era, era.get("current"))
            return era, await self.get_block_hash(birth)
        raise ValueError(f"unsupported era: {era!r}")

    async def create_signed_extrinsic(
        self,
        call: Any,
        keypair: Keypair,
        *,
        era: Optional[dict | str] = None,
        nonce: Optional[int] = None,
        tip: int = 0,
        tip_asset_id: Optional[int] = None,
        signature: Optional[bytes | str] = None,
        hashed_generation_offset: int = 0,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
        expected_spec_version: Optional[int] = None,
        nonce_reserved: bool = False,
    ) -> SignedExtrinsic:
        """Sign a composed call at the current runtime, for submission.

        With no ``nonce`` the account's next index is taken (and cached for
        pipelining); an explicit nonce is pinned into the cache. To sign
        without touching the nonce cache (fee estimation, offline vectors) use
        :meth:`sign_without_nonce_tracking`.
        """
        if is_stateless_pq(keypair):
            if hashed_generation_offset not in (0, 1):
                raise ValueError("Shield nonce offset must be zero or one")
            block_hash = (
                hashed_signing_snapshot.block_hash
                if hashed_signing_snapshot is not None
                else await self.get_chain_finalised_head()
            )
            # An unsupported, disabled, or unregistered on-curve fixed-PQ signer must not
            # consume a local nonce reservation.
            codec = await self._stateless_mldsa_codec(
                block_hash,
                keypair.crypto_type,
                signer_address=keypair.ss58_address,
                call=call,
                pq_outer_signer=self._is_off_curve_pq_outer_signer(keypair),
            )
            _require_spec_version(codec, expected_spec_version)
            registration_checked = False
            if hashed_signing_snapshot is None and signature is None:
                await self._check_stateless_pq_registration(
                    keypair, block_hash, call=call, codec=codec
                )
                registration_checked = True
            sign = partial(
                self._sign_stateless_mldsa,
                call,
                keypair,
                era=era,
                tip=tip,
                tip_asset_id=tip_asset_id,
                signature=signature,
                signing_snapshot=hashed_signing_snapshot,
                block_hash=block_hash,
                expected_spec_version=expected_spec_version,
                _registration_checked=registration_checked,
            )
            if hashed_signing_snapshot is not None:
                expected = hashed_signing_snapshot.nonce + hashed_generation_offset
                if nonce is not None and nonce != expected:
                    raise ValueError("Shield nonce does not match its pinned signing snapshot")
                return await sign(nonce=expected)
            if hashed_generation_offset:
                raise ValueError("a Shield nonce offset requires a signing snapshot")
            return await self._sign_with_reserved_nonce(
                keypair.ss58_address, nonce, sign, nonce_reserved=nonce_reserved
            )
        if is_hashed_account_key(keypair):
            return await self._sign_hashed(
                call,
                keypair,
                era=era,
                nonce=nonce,
                tip=tip,
                tip_asset_id=tip_asset_id,
                signature=signature,
                generation_offset=hashed_generation_offset,
                signing_snapshot=hashed_signing_snapshot,
                expected_spec_version=expected_spec_version,
            )
        if hashed_generation_offset or hashed_signing_snapshot is not None:
            raise ValueError("a generation offset or snapshot is only valid for hashed accounts")
        sign = partial(
            self.sign_without_nonce_tracking,
            call,
            keypair,
            era=era,
            tip=tip,
            tip_asset_id=tip_asset_id,
            signature=signature,
            expected_spec_version=expected_spec_version,
        )
        return await self._sign_with_reserved_nonce(
            keypair.ss58_address, nonce, sign, nonce_reserved=nonce_reserved
        )

    async def _sign_with_reserved_nonce(
        self,
        address: str,
        nonce: int | None,
        sign: Callable[..., Awaitable[SignedExtrinsic]],
        *,
        nonce_reserved: bool,
    ) -> SignedExtrinsic:
        if nonce_reserved:
            if nonce is None:
                raise ValueError("a reserved nonce must be provided for signing")
            return await sign(nonce=nonce)

        replacement = None
        if nonce is None:
            nonce = await self._nonces.reserve(address, managed=True)
            owns_nonce = True
        else:
            owns_nonce = await self._nonces.pin_if_unreserved(address, nonce)
            if not owns_nonce:
                replacement = self._nonces.track_nonce_replacement(address, nonce)
        try:
            extrinsic = await sign(nonce=nonce)
        except BaseException:
            if owns_nonce:
                self._nonces.release(address, nonce, 1)
            elif replacement is not None:
                self._nonces.finish_nonce_replacement(
                    address, nonce, replacement, None, rejected=True
                )
            raise
        deadline = extrinsic.mortal_era_deadline
        if owns_nonce:
            self._nonces.track_mortal_submission(address, nonce, 1, deadline).finish()
        elif replacement is not None:
            self._nonces.finish_nonce_replacement(
                address, nonce, replacement, deadline, rejected=False
            )
        return extrinsic

    async def sign_without_nonce_tracking(
        self,
        call: Any,
        keypair: Keypair,
        *,
        nonce: int,
        era: Optional[dict | str] = None,
        tip: int = 0,
        tip_asset_id: Optional[int] = None,
        signature: Optional[bytes | str] = None,
        expected_spec_version: Optional[int] = None,
    ) -> SignedExtrinsic:
        """Sign at an explicit nonce without recording it in the nonce cache.

        For extrinsics that will not be submitted from this session (fee
        estimation, externally-submitted payloads, deterministic test vectors).
        """
        if is_stateless_pq(keypair):
            return await self._sign_stateless_mldsa(
                call,
                keypair,
                era=era,
                nonce=nonce,
                tip=tip,
                tip_asset_id=tip_asset_id,
                signature=signature,
                expected_spec_version=expected_spec_version,
            )
        if is_hashed_account_key(keypair):
            return await self._sign_hashed(
                call,
                keypair,
                era=era,
                nonce=nonce,
                tip=tip,
                tip_asset_id=tip_asset_id,
                signature=signature,
                expected_spec_version=expected_spec_version,
            )
        if (
            getattr(keypair, "is_pq_migration", False)
            and signature is None
            and not getattr(keypair, "_skip_verify_binding", False)
        ):
            from ..pq_migration import verify_binding

            await verify_binding(self, keypair)
        codec = await self._runtimes.codec_at(None)
        _require_spec_version(codec, expected_spec_version)
        era, era_block_hash = await self._normalize_era(era)
        return await _sign_and_assemble(
            codec,
            call,
            keypair,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=await self.genesis_hash(),
            era_block_hash=era_block_hash,
            signature=signature,
        )

    @staticmethod
    def _combine_sudo_modes(left: str, right: str) -> str:
        if left == "full" and right == "full":
            return "full"
        if left == "none" or right == "none":
            return "none"
        return "disabled_pause_only"

    async def _sudo_override_mode_at(
        self,
        signer_address: Optional[str],
        block_hash: str,
        *,
        call: Any = None,
        codec: Any = None,
        pq_outer_signer: bool = False,
        rotating_pq_outer_signer: bool = False,
    ) -> str:
        if not signer_address:
            return "none"
        try:
            sudo_key = await self.query("Sudo", "Key", block_hash=block_hash)
        except Exception:
            return "none"
        if not sudo_key:
            return "none"
        candidates: list[Any] = []
        if call is not None:
            candidates.append(call)
        ctx_call = _SUDO_CALL_CONTEXT.get()
        if ctx_call is not None and ctx_call is not call:
            candidates.append(ctx_call)
        if not candidates:
            return "none"
        best = "none"
        try:
            active_codec = codec if codec is not None else await self._runtimes.codec_at(block_hash)
            for candidate in candidates:
                decoded = await self._decode_call_dict(candidate, active_codec)
                if decoded is None:
                    continue
                mode = await self._call_targets_sudo(
                    signer_address,
                    decoded,
                    str(sudo_key),
                    block_hash,
                    active_codec,
                    (),
                    0,
                    outer_signer=signer_address,
                    pq_outer_signer=pq_outer_signer,
                    rotating_pq_outer_signer=rotating_pq_outer_signer,
                )
                if mode == "full":
                    return "full"
                if mode == "disabled_pause_only":
                    best = "disabled_pause_only"
            return best
        except Exception:
            return "none"

    async def _is_sudo_key_at(
        self,
        signer_address: Optional[str],
        block_hash: str,
        *,
        call: Any = None,
        codec: Any = None,
        pq_outer_signer: bool = False,
        rotating_pq_outer_signer: bool = False,
    ) -> bool:
        return (
            await self._sudo_override_mode_at(
                signer_address,
                block_hash,
                call=call,
                codec=codec,
                pq_outer_signer=pq_outer_signer,
                rotating_pq_outer_signer=rotating_pq_outer_signer,
            )
            == "full"
        )

    async def _decode_call_dict(self, call: Any, codec: Any) -> Optional[dict]:
        if isinstance(call, dict) and "call_module" in call and "call_function" in call:
            return call
        if isinstance(call, str) and call.startswith("0x"):
            raw = bytes.fromhex(call[2:])
        elif hasattr(call, "data"):
            raw = bytes(call.data)
        elif isinstance(call, (bytes, bytearray, memoryview)):
            raw = bytes(call)
        else:
            return None
        decoded = codec.decode_call(raw)
        return decoded if isinstance(decoded, dict) else None

    @staticmethod
    def _ss58_from_arg(value: Any) -> Optional[str]:
        if isinstance(value, str):
            return value
        if isinstance(value, dict):
            return SubstrateConnection._ss58_from_arg(value.get("Id"))
        return None

    @staticmethod
    def _proxy_filters_allow(filters: tuple[str, ...], call_dict: dict) -> bool:
        module = call_dict.get("call_module")
        func = call_dict.get("call_function")
        for proxy_type in filters:
            if proxy_type == "Any":
                continue
            if (
                proxy_type == "SudoUncheckedSetCode"
                and module == "Sudo"
                and func == "sudo_unchecked_weight"
            ):
                args = {a["name"]: a["value"] for a in (call_dict.get("call_args") or [])}
                nested = args.get("call")
                if (
                    isinstance(nested, dict)
                    and nested.get("call_module") == "System"
                    and nested.get("call_function") == "set_code"
                ):
                    continue
            return False
        return True

    @staticmethod
    def _derivative_ss58(origin_ss58: str, index: int, *, safe: bool) -> Optional[str]:
        who = bytes.fromhex(_ss58_decode(origin_ss58))
        idx_bytes = int(index).to_bytes(2, "little")
        if not safe:
            digest = blake2b(b"modlpy/utilisuba" + who + idx_bytes, digest_size=32).digest()
            return _ss58_encode(digest, SS58_FORMAT)
        domain = b"subtensor/safe-derivative/v1"
        prefix = bytes([len(domain) << 2]) + domain + who + idx_bytes
        for attempt in range(64):
            cand = blake2b(prefix + bytes((attempt,)), digest_size=32).digest()
            if rejects_legacy_public_keys(cand):
                return _ss58_encode(cand, SS58_FORMAT)
        return None

    async def _storage_present(
        self, module: str, storage: str, params: list, block_hash: str
    ) -> bool:
        return await self.storage_exists(module, storage, params, block_hash=block_hash)

    async def _compatible_authority(self, account: str, authority: str, block_hash: str) -> bool:
        """Mirror runtime ``compatible_authority`` used by sudo proxy classification."""
        real_mldsa = await self._storage_present(
            "HashedAccounts", "MlDsaAccounts", [account], block_hash
        )
        real_derived = await self._storage_present(
            "HashedAccounts", "DerivedAuthorities", [account], block_hash
        )
        real_hashed = await self._storage_present(
            "HashedAccounts", "Accounts", [account], block_hash
        )
        real_stateless = await self._storage_present(
            "HashedAccounts", "StatelessPqAuthorities", [account], block_hash
        )
        real_pq_key = await self._storage_present("PqKeys", "PqKeyOf", [account], block_hash)
        real_commitment = await self.query(
            "PqKeys", "PqCommitmentOf", [account], block_hash=block_hash
        )
        real_non_ecc = real_pq_key or _nonzero_mldsa65(real_commitment)
        real_bound = real_pq_key or real_commitment is not None
        if real_mldsa or real_derived:
            floor = "pq"
        elif real_hashed:
            floor = "pq" if (real_non_ecc or real_stateless) else "committed"
        elif real_stateless or real_non_ecc:
            floor = "pq"
        elif real_bound:
            floor = "committed"
        else:
            floor = "unrestricted"
        if floor == "unrestricted":
            return True
        delegate_verified = await self._storage_present(
            "HashedAccounts", "VerifiedDerivedPq", [authority], block_hash
        )
        delegate_mldsa = await self._storage_present(
            "HashedAccounts", "MlDsaAccounts", [authority], block_hash
        )
        delegate_stateless = await self._storage_present(
            "HashedAccounts", "StatelessPqAuthorities", [authority], block_hash
        )
        delegate_pq_key = await self._storage_present(
            "PqKeys", "PqKeyOf", [authority], block_hash
        )
        delegate_hashed = await self._storage_present(
            "HashedAccounts", "Accounts", [authority], block_hash
        )
        delegate_derived = await self._storage_present(
            "HashedAccounts", "DerivedAuthorities", [authority], block_hash
        )
        delegate_commitment = await self.query(
            "PqKeys", "PqCommitmentOf", [authority], block_hash=block_hash
        )
        delegate_non_ecc = delegate_pq_key or _nonzero_mldsa65(delegate_commitment)
        delegate_bound = delegate_pq_key or delegate_commitment is not None
        if floor == "pq":
            return bool(
                delegate_verified or delegate_mldsa or delegate_stateless or delegate_non_ecc
            )
        return bool(
            delegate_hashed
            or delegate_mldsa
            or delegate_derived
            or delegate_stateless
            or delegate_bound
        )

    async def _is_direct_any_sudo_delegate(
        self, origin: str, sudo_key: str, block_hash: str
    ) -> bool:
        if not await self._compatible_authority(sudo_key, origin, block_hash):
            return False
        proxies_val = await self.query("Proxy", "Proxies", [sudo_key], block_hash=block_hash)
        grants = (proxies_val or ([], 0))[0] or []
        return any(
            g.get("delegate") == origin
            and g.get("proxy_type") == "Any"
            and int(g.get("delay", 0)) == 0
            for g in grants
        )

    async def _multisig_call_mode(
        self,
        origin: str,
        ms_address: str,
        threshold: int,
        args: dict[str, Any],
        raw_inner: Any,
        inner: dict,
        block_hash: str,
        codec: Any,
    ) -> str:
        maybe_tp = args.get("maybe_timepoint")
        tp: Optional[tuple[int, int]] = None
        if isinstance(maybe_tp, dict) and "height" in maybe_tp and "index" in maybe_tp:
            tp = (int(maybe_tp["height"]), int(maybe_tp["index"]))
        elif maybe_tp is not None:
            return "none"

        call_hash_hex: Optional[str] = None
        raw_hash = inner.get("call_hash")
        if isinstance(raw_hash, str) and raw_hash.startswith("0x") and len(raw_hash) == 66:
            call_hash_hex = raw_hash.lower()
        elif isinstance(raw_hash, (bytes, bytearray, memoryview)) and len(raw_hash) == 32:
            call_hash_hex = "0x" + bytes(raw_hash).hex()
        elif hasattr(raw_inner, "call_hash"):
            call_hash_hex = "0x" + bytes(raw_inner.call_hash).hex()
        elif hasattr(raw_inner, "data"):
            call_hash_hex = "0x" + blake2b(bytes(raw_inner.data), digest_size=32).hexdigest()
        elif isinstance(raw_inner, (bytes, bytearray, memoryview)):
            call_hash_hex = "0x" + blake2b(bytes(raw_inner), digest_size=32).hexdigest()
        elif hasattr(codec, "call_hash"):
            try:
                inner_params = {a["name"]: a["value"] for a in (inner.get("call_args") or [])}
                composed = (
                    codec.compose_call(inner["call_module"], inner["call_function"], inner_params)
                    if hasattr(codec, "compose_call")
                    else raw_inner
                )
                call_hash_hex = "0x" + bytes(codec.call_hash(composed)).hex()
            except Exception:
                call_hash_hex = None
        if call_hash_hex is None:
            return "none"

        pending = await self.query(
            "Multisig", "Multisigs", [ms_address, call_hash_hex], block_hash=block_hash
        )
        if pending is None:
            pending = await self.query(
                "Multisig",
                "Multisigs",
                [ms_address, bytes.fromhex(call_hash_hex[2:])],
                block_hash=block_hash,
            )
        if pending is None:
            return "disabled_pause_only" if tp is None else "none"
        if tp is None:
            return "none"
        when = pending.get("when")
        if (
            not isinstance(when, dict)
            or (int(when.get("height", -1)), int(when.get("index", -1))) != tp
        ):
            return "none"
        approvals_list = pending.get("approvals") or []
        existing = len(approvals_list)
        already_approved = origin in {str(a) for a in approvals_list}
        approvals = existing + 1 if (not already_approved and existing < threshold) else existing
        if approvals >= threshold:
            max_weight = args.get("max_weight")
            if (
                isinstance(max_weight, dict)
                and "ref_time" in max_weight
                and "proof_size" in max_weight
            ):
                return "full"
            return "none"
        if already_approved:
            return "none"
        return "disabled_pause_only"

    @staticmethod
    def _is_off_curve_pq_outer_signer(keypair: Any) -> bool:
        pk = getattr(keypair, "public_key", None)
        if not isinstance(pk, (bytes, bytearray, memoryview)) or len(pk) != 32:
            return False
        return rejects_legacy_public_keys(bytes(pk))

    async def _requires_pq_derived_protection(self, origin: str, block_hash: str) -> bool:
        for storage in ("MlDsaAccounts", "DerivedAuthorities"):
            try:
                if (
                    await self.query("HashedAccounts", storage, [origin], block_hash=block_hash)
                    is not None
                ):
                    return True
            except Exception:
                continue
        for storage in ("PqKeyOf", "PqCommitmentOf"):
            try:
                if await self.query("PqKeys", storage, [origin], block_hash=block_hash) is not None:
                    return True
            except Exception:
                continue
        return False

    async def _is_known_pq_parent(self, origin: str, block_hash: str) -> bool:
        if await self._requires_pq_derived_protection(origin, block_hash):
            return True
        try:
            return (
                await self.query(
                    "HashedAccounts", "StatelessPqAuthorities", [origin], block_hash=block_hash
                )
                is not None
            )
        except Exception:
            return False

    async def _can_reserve_registration_deposit(
        self, origin: str, block_hash: str, codec: Any
    ) -> bool:
        if (
            await self.query("AdminUtils", "HashedAccountsEnabled", block_hash=block_hash)
            is not True
        ):
            return False
        deposit = await self.query(
            "HashedAccounts", "HashedAccountRegistrationDeposit", block_hash=block_hash
        )
        if deposit is None:
            deposit = codec.constant("HashedAccounts", "MlDsaRegistrationDeposit")
        deposit_rao = max(0, int(deposit or 0))
        if deposit_rao == 0:
            return True
        account = await self.query("System", "Account", [origin], block_hash=block_hash)
        data = (account or {}).get("data") or {}
        free = int(data.get("free", 0))
        frozen = int(data.get("frozen", 0))
        ed = int(codec.constant("Balances", "ExistentialDeposit") or 0)
        return free >= deposit_rao + max(frozen, ed)

    async def _call_targets_sudo(
        self,
        origin: str,
        call_dict: dict,
        sudo_key: str,
        block_hash: str,
        codec: Any,
        proxy_filters: tuple[str, ...],
        depth: int = 0,
        *,
        outer_signer: str = "",
        pq_outer_signer: bool = False,
        rotating_pq_outer_signer: bool = False,
    ) -> str:
        if depth >= 8 or not self._proxy_filters_allow(proxy_filters, call_dict):
            return "none"
        module = call_dict.get("call_module")
        func = call_dict.get("call_function")
        args = {a["name"]: a["value"] for a in (call_dict.get("call_args") or [])}

        if module == "Sudo":
            return "full" if origin == sudo_key else "none"
        if module == "MevShield" and func == "submit_encrypted":
            if (
                depth == 0
                and not proxy_filters
                and (
                    origin == sudo_key
                    or await self._is_direct_any_sudo_delegate(origin, sudo_key, block_hash)
                )
            ):
                return "full"
            return "none"
        if module == "Utility":
            if func in ("batch", "batch_all", "force_batch"):
                calls = args.get("calls") or []
                if not calls:
                    return "none"
                acc = "full"
                for raw_inner in calls:
                    inner = await self._decode_call_dict(raw_inner, codec)
                    if inner is None:
                        return "none"
                    mode = await self._call_targets_sudo(
                        origin,
                        inner,
                        sudo_key,
                        block_hash,
                        codec,
                        proxy_filters,
                        depth + 1,
                        outer_signer=outer_signer,
                        pq_outer_signer=pq_outer_signer,
                        rotating_pq_outer_signer=rotating_pq_outer_signer,
                    )
                    acc = self._combine_sudo_modes(acc, mode)
                    if acc == "none":
                        return "none"
                return acc
            if func == "if_else":
                main = await self._decode_call_dict(args.get("main"), codec)
                fallback = await self._decode_call_dict(args.get("fallback"), codec)
                if main is None or fallback is None:
                    return "none"
                m = await self._call_targets_sudo(
                    origin,
                    main,
                    sudo_key,
                    block_hash,
                    codec,
                    proxy_filters,
                    depth + 1,
                    outer_signer=outer_signer,
                    pq_outer_signer=pq_outer_signer,
                    rotating_pq_outer_signer=rotating_pq_outer_signer,
                )
                f = await self._call_targets_sudo(
                    origin,
                    fallback,
                    sudo_key,
                    block_hash,
                    codec,
                    proxy_filters,
                    depth + 1,
                    outer_signer=outer_signer,
                    pq_outer_signer=pq_outer_signer,
                    rotating_pq_outer_signer=rotating_pq_outer_signer,
                )
                return self._combine_sudo_modes(m, f)
            if func in ("as_derivative", "as_protected_derivative", "as_safe_derivative"):
                index = int(args["index"])
                if func == "as_derivative":
                    if (
                        rotating_pq_outer_signer and origin == outer_signer
                    ) or await self._requires_pq_derived_protection(origin, block_hash):
                        return "none"
                elif func == "as_protected_derivative":
                    allowed_parent = (
                        (pq_outer_signer or rotating_pq_outer_signer) and origin == outer_signer
                    ) or await self._is_known_pq_parent(origin, block_hash)
                    if not allowed_parent:
                        return "none"
                child = self._derivative_ss58(origin, index, safe=(func == "as_safe_derivative"))
                inner = await self._decode_call_dict(args.get("call"), codec)
                if child is None or inner is None:
                    return "none"
                existing_derived = None
                if func == "as_protected_derivative":
                    existing_derived = await self.query(
                        "HashedAccounts", "DerivedAuthorities", [child], block_hash=block_hash
                    )
                    if existing_derived is not None:
                        desc = (
                            existing_derived.get("descriptor")
                            if isinstance(existing_derived, dict)
                            else None
                        )
                        if desc != {"Derivative": {"parent": origin, "index": index}}:
                            return "none"
                inner_mode = await self._call_targets_sudo(
                    child,
                    inner,
                    sudo_key,
                    block_hash,
                    codec,
                    proxy_filters,
                    depth + 1,
                    outer_signer=outer_signer,
                    pq_outer_signer=pq_outer_signer,
                    rotating_pq_outer_signer=rotating_pq_outer_signer,
                )
                if (
                    func == "as_protected_derivative"
                    and existing_derived is None
                    and inner_mode != "full"
                    and not await self._can_reserve_registration_deposit(origin, block_hash, codec)
                ):
                    return "none"
                return inner_mode
            return "none"
        if module == "Multisig" and func in (
            "as_multi",
            "as_multi_safe",
            "as_multi_threshold_1",
            "as_multi_threshold_1_safe",
        ):
            others = [self._ss58_from_arg(a) for a in (args.get("other_signatories") or [])]
            if any(o is None for o in others):
                return "none"
            other_addrs = [str(o) for o in others]
            other_keys = [bytes.fromhex(_ss58_decode(o)) for o in other_addrs]
            if not other_keys or origin in other_addrs:
                return "none"
            if any(other_keys[i] >= other_keys[i + 1] for i in range(len(other_keys) - 1)):
                return "none"
            safe = func.endswith("_safe")
            threshold_1 = "threshold_1" in func
            threshold = 1 if threshold_1 else int(args.get("threshold", 0))
            if not threshold_1 and threshold < 2:
                return "none"
            if threshold < 1 or threshold > len(other_addrs) + 1:
                return "none"
            ms_acct = _multisig_account(
                [origin, *other_addrs],
                threshold,
                SS58_FORMAT,
                account_mode="safe" if safe else "legacy",
            )
            raw_inner = args.get("call")
            inner = await self._decode_call_dict(raw_inner, codec)
            if inner is None:
                return "none"
            inner_mode = await self._call_targets_sudo(
                ms_acct.ss58_address,
                inner,
                sudo_key,
                block_hash,
                codec,
                (),
                depth + 1,
                outer_signer=outer_signer,
                pq_outer_signer=pq_outer_signer,
                rotating_pq_outer_signer=rotating_pq_outer_signer,
            )
            if threshold_1:
                return inner_mode
            if inner_mode == "none":
                return "none"
            ms_mode = await self._multisig_call_mode(
                origin, ms_acct.ss58_address, threshold, args, raw_inner, inner, block_hash, codec
            )
            return self._combine_sudo_modes(ms_mode, inner_mode)
        if module == "Proxy" and func in ("proxy", "proxy_announced"):
            real = self._ss58_from_arg(args.get("real"))
            if not real:
                return "none"
            delegate_for_policy = origin
            if func == "proxy_announced":
                delegate_for_policy = self._ss58_from_arg(args.get("delegate")) or origin
            if not await self._compatible_authority(real, delegate_for_policy, block_hash):
                return "none"
            if func == "proxy_announced":
                delegate_arg = self._ss58_from_arg(args.get("delegate"))
                if delegate_arg != origin:
                    return "none"
            force_type = args.get("force_proxy_type")
            proxies_val = await self.query("Proxy", "Proxies", [real], block_hash=block_hash)
            grants = (proxies_val or ([], 0))[0] or []
            matched = next(
                (
                    g
                    for g in grants
                    if g.get("delegate") == origin
                    and (force_type is None or g.get("proxy_type") == force_type)
                ),
                None,
            )
            if matched is None:
                return "none"
            delay = int(matched.get("delay", 0))
            inner = await self._decode_call_dict(args.get("call"), codec)
            if inner is None:
                return "none"
            if func == "proxy":
                if delay != 0:
                    return "none"
            else:
                inner_hash = str(inner.get("call_hash") or "").lower()
                anns_val = await self.query(
                    "Proxy", "Announcements", [origin], block_hash=block_hash
                )
                anns = (anns_val or ([], 0))[0] or []
                now = int(await self.get_block_number(block_hash))
                valid_from = await self.query(
                    "Proxy", "AnnouncementValidFrom", block_hash=block_hash
                )
                if not any(
                    ann.get("real") == real
                    and str(ann.get("call_hash") or "").lower() == inner_hash
                    and (valid_from is None or int(ann.get("height", -1)) >= int(valid_from))
                    and now - int(ann.get("height", now + 1)) >= delay
                    for ann in anns
                ):
                    return "none"
            next_filters = (*proxy_filters, str(matched.get("proxy_type")))
            return await self._call_targets_sudo(
                real,
                inner,
                sudo_key,
                block_hash,
                codec,
                next_filters,
                depth + 1,
                outer_signer=outer_signer,
                pq_outer_signer=pq_outer_signer,
                rotating_pq_outer_signer=rotating_pq_outer_signer,
            )
        return "none"

    async def _stateless_mldsa_codec(
        self,
        block_hash: str,
        crypto_type: int = 8,
        *,
        signer_address: Optional[str] = None,
        call: Any = None,
        pq_outer_signer: bool = False,
    ):
        if not block_hash:
            raise SubstrateRequestException("could not resolve finalized runtime")
        codec = await self._runtimes.codec_at(block_hash)
        constant = (
            "FalconAccountProfiles"
            if crypto_type in FALCON_CRYPTO_TYPES
            else "MldsaAccountProfiles"
        )
        if not supports_fixed_profile(
            codec.constant("HashedAccounts", constant), PQ_PROFILES[crypto_type]
        ):
            raise SubstrateRequestException(
                "runtime does not support this standard post-quantum account profile"
            )
        if await self.query(
            "AdminUtils", "HashedAccountsEnabled", block_hash=block_hash
        ) is not True and (
            await self._sudo_override_mode_at(
                signer_address,
                block_hash,
                call=call,
                codec=codec,
                pq_outer_signer=pq_outer_signer,
            )
            not in ("disabled_pause_only", "full")
        ):
            raise SubstrateRequestException("post-quantum authorization is disabled on this chain")
        return codec

    async def _check_stateless_pq_registration(
        self,
        keypair: Any,
        block_hash: str,
        *,
        call: Any = None,
        codec: Any = None,
    ) -> None:
        from ..hashed import descriptor_bytes

        if rejects_legacy_public_keys(bytes(keypair.public_key)):
            return
        state = await self.query(
            "HashedAccounts",
            "MlDsaAccounts",
            [keypair.ss58_address],
            block_hash=block_hash,
        )
        if state is None:
            if not await self._is_sudo_key_at(
                keypair.ss58_address, block_hash, call=call, codec=codec
            ):
                raise SubstrateRequestException(
                    "hashed account is not registered; fund or swap to its local wallet "
                    "name from an existing wallet, or have a sponsor register its public "
                    "descriptor"
                )
            return
        try:
            matches = descriptor_bytes(state["descriptor"]) == bytes(keypair.hashed_descriptor)
        except (KeyError, TypeError, ValueError) as error:
            raise SubstrateRequestException(
                "registered hashed account does not match this wallet"
            ) from error
        if not matches:
            raise SubstrateRequestException("registered hashed account does not match this wallet")

    async def _normalize_era_at(self, era, block_hash, codec):
        if not era or era == IMMORTAL:
            return IMMORTAL, await self.genesis_hash()
        if not isinstance(era, dict):
            raise ValueError(f"unsupported era: {era!r}")
        era = dict(era)
        if "current" not in era and "phase" not in era:
            era["current"] = await self.get_block_number(block_hash)
        if birth_hash := era.pop("birth_hash", None):
            return era, birth_hash
        birth = codec.era_birth(era, era.get("current"))
        return era, await self.get_block_hash(birth)

    async def _sign_stateless_mldsa(
        self,
        call,
        keypair,
        *,
        era,
        nonce,
        tip,
        tip_asset_id,
        signature,
        signing_snapshot=None,
        block_hash=None,
        expected_spec_version: Optional[int] = None,
        _registration_checked: bool = False,
    ):
        try:
            evaluate_policy("transaction.signing_bounds", {"nonce": nonce, "period": None})
        except (TypeError, ValueError) as error:
            raise ValueError("standard post-quantum nonce is exhausted or invalid") from error
        block_hash = (
            signing_snapshot.block_hash
            if signing_snapshot is not None
            else block_hash or await self.get_chain_finalised_head()
        )
        codec = await self._stateless_mldsa_codec(
            block_hash,
            keypair.crypto_type,
            signer_address=keypair.ss58_address,
            call=call,
            pq_outer_signer=self._is_off_curve_pq_outer_signer(keypair),
        )
        _require_spec_version(codec, expected_spec_version)
        if signing_snapshot is None and signature is None and not _registration_checked:
            await self._check_stateless_pq_registration(keypair, block_hash, call=call, codec=codec)
        if signing_snapshot is not None and (
            signing_snapshot.address != keypair.ss58_address
            or signing_snapshot.crypto_type != keypair.crypto_type
            or signing_snapshot.descriptor != bytes(keypair.hashed_descriptor)
            or signing_snapshot.generation != 0
            or signing_snapshot.commitment != signing_snapshot.descriptor[2:]
        ):
            raise ValueError("standard post-quantum signing snapshot does not match this wallet")
        if signature == bytes(64):
            public_key_length, signature_length = pq_lengths(keypair.crypto_type)
            signature = (
                bytes(keypair.public_key)
                + bytes((2, PQ_PROFILES[keypair.crypto_type]))
                + bytes(8 + public_key_length)
                + bytes([1]) * 64
                + bytes(signature_length)
            )
        elif signature is None:
            from ..signing import _check_signer_identity, _signer_identity

            expected = _signer_identity(keypair)
            current_key = keypair.at_generation(0)
            _check_signer_identity(current_key, expected)
            keypair = current_key
        era, era_block_hash = await self._normalize_era_at(era, block_hash, codec)
        return await _sign_and_assemble(
            codec,
            call,
            keypair,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=await self.genesis_hash(),
            era_block_hash=era_block_hash,
            signature=signature,
        )

    async def _hashed_snapshot_at(
        self, keypair, block_hash: str, *, call: Any = None
    ) -> HashedSigningSnapshot:
        from ..hashed import descriptor_bytes, raw_bytes

        if not block_hash:
            raise SubstrateRequestException("could not resolve finalized account authority block")
        if is_stateless_pq(keypair):
            codec = await self._stateless_mldsa_codec(
                block_hash,
                keypair.crypto_type,
                signer_address=keypair.ss58_address,
                call=call,
                pq_outer_signer=self._is_off_curve_pq_outer_signer(keypair),
            )
            descriptor = bytes(keypair.hashed_descriptor)
            await self._check_stateless_pq_registration(keypair, block_hash, call=call, codec=codec)
            account = await self.query(
                "System", "Account", [keypair.ss58_address], block_hash=block_hash
            )
            return HashedSigningSnapshot(
                block_hash,
                keypair.ss58_address,
                keypair.crypto_type,
                descriptor,
                0,
                descriptor[2:],
                int((account or {}).get("nonce", 0)),
            )
        mldsa = keypair.crypto_type in PQ_CRYPTO_TYPES
        codec = await self._runtimes.codec_at(block_hash)
        if codec.constant("HashedAccounts", "RegistrationDeposit") is None:
            raise SubstrateRequestException("runtime does not support hashed accounts")
        if mldsa and codec.constant("HashedAccounts", "MlDsaRegistrationDeposit") is None:
            raise SubstrateRequestException("runtime does not support post-quantum accounts")
        if keypair.crypto_type in FALCON_CRYPTO_TYPES and not supports_fixed_profile(
            codec.constant("HashedAccounts", "FalconAccountProfiles"),
            PQ_PROFILES[keypair.crypto_type],
        ):
            raise SubstrateRequestException("runtime does not support this Falcon account profile")
        master_enabled = await self.query(
            "AdminUtils", "HashedAccountsEnabled", block_hash=block_hash
        )
        sudo_mode: Optional[str] = None
        if master_enabled is not True:
            sudo_mode = await self._sudo_override_mode_at(
                keypair.ss58_address,
                block_hash,
                call=call,
                codec=codec,
                pq_outer_signer=mldsa,
                rotating_pq_outer_signer=mldsa,
            )
            if sudo_mode not in ("disabled_pause_only", "full"):
                migrated_v1 = False
                if not mldsa:
                    try:
                        migrated_v1 = await self.storage_exists(
                            "PqKeys",
                            "MigratedAccounts",
                            [keypair.ss58_address],
                            block_hash=block_hash,
                        )
                    except (AttributeError, KeyError, StorageFunctionNotFound):
                        migrated_v1 = False
                frozen_v1 = False
                if not mldsa and not migrated_v1:
                    with suppress(AttributeError, KeyError, StorageFunctionNotFound):
                        frozen_v1 = (
                            await self.query("PqKeys", "EcFrozen", block_hash=block_hash) is True
                        )
                if not (migrated_v1 or frozen_v1):
                    raise SubstrateRequestException("hashed accounts are not enabled on this chain")
        state, account = await asyncio.gather(
            self.query(
                "HashedAccounts",
                "MlDsaAccounts" if mldsa else "Accounts",
                [keypair.ss58_address],
                block_hash=block_hash,
            ),
            self.query("System", "Account", [keypair.ss58_address], block_hash=block_hash),
        )
        if state is None:
            from ..hashed import quote_hashed_registration_deposit

            free_balance = int(((account or {}).get("data") or {}).get("free", 0))
            off_curve = rejects_legacy_public_keys(bytes(keypair.public_key))
            if sudo_mode is None:
                sudo_mode = await self._sudo_override_mode_at(
                    keypair.ss58_address,
                    block_hash,
                    call=call,
                    codec=codec,
                    pq_outer_signer=mldsa,
                    rotating_pq_outer_signer=mldsa,
                )
            if sudo_mode == "full":
                descriptor = bytes(keypair.hashed_descriptor)
                return HashedSigningSnapshot(
                    block_hash,
                    keypair.ss58_address,
                    keypair.crypto_type,
                    descriptor,
                    0,
                    descriptor[2:],
                    int((account or {}).get("nonce", 0)),
                    0,
                )
            if master_enabled is not True:
                raise SubstrateRequestException("hashed accounts are not enabled on this chain")
            if (
                off_curve
                and free_balance > 0
                and codec.constant("HashedAccounts", "OffCurveAutoRegister") is True
            ):
                legacy_constant = "MlDsaRegistrationDeposit" if mldsa else "RegistrationDeposit"
                quote = await quote_hashed_registration_deposit(
                    self, legacy_constant, block_hash=block_hash
                )
                if free_balance >= quote.amount_rao:
                    descriptor = bytes(keypair.hashed_descriptor)
                    return HashedSigningSnapshot(
                        block_hash,
                        keypair.ss58_address,
                        keypair.crypto_type,
                        descriptor,
                        0,
                        descriptor[2:],
                        int((account or {}).get("nonce", 0)),
                        quote.amount_rao,
                    )
                raise SubstrateRequestException(
                    "unregistered off-curve hashed account has insufficient free balance "
                    f"({free_balance} rao) for the first-spend registration deposit "
                    f"({quote.amount_rao} rao)"
                )
            raise SubstrateRequestException(
                "hashed account is not registered; fund or swap to its local wallet name "
                "from an existing wallet, or have a sponsor register its public descriptor"
            )
        try:
            generation = int(state["generation"])
            commitment = raw_bytes(state["commitment"])
            confirmed_nonce = int((account or {}).get("nonce", 0))
            if evaluate_policy(
                "transaction.authority_snapshot",
                {
                    "descriptor": descriptor_bytes(state["descriptor"]),
                    "expected_descriptor": bytes(keypair.hashed_descriptor),
                    "generation": generation,
                    "commitment": commitment,
                },
            ):
                raise ValueError("invalid registered authority")
        except (KeyError, TypeError, ValueError) as error:
            raise SubstrateRequestException(
                "registered hashed account does not match this wallet"
            ) from error

        return HashedSigningSnapshot(
            block_hash,
            keypair.ss58_address,
            keypair.crypto_type,
            descriptor_bytes(state["descriptor"]),
            generation,
            commitment,
            confirmed_nonce,
        )

    async def prepare_hashed_snapshot(
        self, keypair, *, reserve_nonces=False, call: Any = None
    ) -> HashedSigningSnapshot:
        """Pin both Shield proofs to finalized authority before signing either."""
        if not is_hashed_account_key(keypair):
            raise ValueError("a signing snapshot requires a hashed account")
        finalized = await self.get_chain_finalised_head()
        if not finalized:
            raise SubstrateRequestException("could not resolve finalized hashed authority")
        snapshot = await self._hashed_snapshot_at(keypair, finalized, call=call)
        if is_stateless_pq(keypair):
            nonce = (
                await self._nonces.reserve(keypair.ss58_address, 2, managed=True)
                if reserve_nonces
                else await self._nonces.next_for(keypair.ss58_address, use_cache=False)
            )
            return replace(snapshot, nonce=nonce)
        if await self._nonces.next_for(keypair.ss58_address, use_cache=False) != snapshot.nonce:
            raise SubstrateRequestException(
                "hashed account has a pending transaction; "
                "wait for finalization before preparing Shield"
            )
        return snapshot

    async def _sign_hashed(
        self,
        call: Any,
        keypair: Any,
        *,
        nonce: Optional[int],
        era: Optional[dict | str],
        tip: int,
        tip_asset_id: Optional[int],
        signature: Optional[bytes | str],
        generation_offset: int = 0,
        signing_snapshot: Optional[HashedSigningSnapshot] = None,
        expected_spec_version: Optional[int] = None,
    ) -> SignedExtrinsic:
        """Recover current authority from chain state, never from local counters.

        A rotation and the account nonce are separate state. Pin both reads to
        the same head; do not pre-sign future generations or pipeline nonces.
        Rebuilding after a failed dispatch works because rotation is consumed
        by authorization even when the dispatched call fails.
        """
        if generation_offset not in (0, 1):
            raise ValueError("hashed generation offset must be zero or one for a Shield inner call")
        mldsa = keypair.crypto_type in PQ_CRYPTO_TYPES
        block_hash = (
            signing_snapshot.block_hash
            if signing_snapshot is not None
            else await self.get_chain_finalised_head()
        )
        if not block_hash:
            raise SubstrateRequestException("could not resolve finalized hashed signing state")
        snapshot = await self._hashed_snapshot_at(keypair, block_hash, call=call)
        if signing_snapshot is not None and not snapshot.same_authority(signing_snapshot):
            raise SubstrateRequestException(
                "hashed signing snapshot does not match the pinned account authority"
            )
        generation, commitment, confirmed_nonce = (
            snapshot.generation,
            snapshot.commitment,
            snapshot.nonce,
        )
        if evaluate_policy(
            "transaction.authority_snapshot",
            {
                "descriptor": snapshot.descriptor,
                "expected_descriptor": bytes(keypair.hashed_descriptor),
                "generation": generation,
                "commitment": commitment,
                "offset": generation_offset,
            },
        ):
            raise SubstrateRequestException("hashed signing generation is exhausted")
        codec = await self._runtimes.codec_at(block_hash)
        _require_spec_version(codec, expected_spec_version)

        if signature is None:
            pending_nonce = await self._nonces.next_for(keypair.ss58_address, use_cache=False)
            nonce_reason = evaluate_policy(
                "transaction.authority_nonce",
                {
                    "pending": pending_nonce,
                    "finalized": confirmed_nonce,
                    "requested": nonce,
                    "offset": generation_offset,
                },
            )
            if nonce_reason == "pending":
                raise SubstrateRequestException(
                    "hashed account has a pending transaction; "
                    "wait for finalization before signing again"
                )
            if nonce_reason == "requested":
                raise SubstrateRequestException(
                    "hashed accounts must use the current on-chain nonce; refresh and sign again"
                )
            from ..signing import _check_signer_identity, _signer_identity

            expected = _signer_identity(keypair)
            current_key = keypair.at_generation(generation)
            _check_signer_identity(current_key, expected)
            if bytes(current_key.hashed_current_commitment) != commitment:
                raise SubstrateRequestException(
                    "derived hashed signing key does not match the current on-chain commitment"
                )
            keypair = (
                current_key.at_generation(generation + generation_offset)
                if generation_offset
                else current_key
            )
            if generation_offset:
                _check_signer_identity(keypair, expected)
        elif signature == b"\x00" * 64:
            # Quote the complete envelope without disclosing a signer or
            # unlocking a public wallet. These proofs can never authorize use.
            if mldsa:
                public_key_length, signature_length = pq_lengths(keypair.crypto_type)
                signature = (
                    bytes(keypair.public_key)
                    + bytes(keypair.hashed_descriptor)[:2]
                    + generation.to_bytes(8, "little")
                    + bytes(public_key_length)
                    + bytes([1]) * 64
                    + bytes(signature_length)
                )
            else:
                signature = generation.to_bytes(8, "little") + b"\x00" * (
                    hashed_proof_length(keypair.crypto_type) - 8
                )
        era, era_block_hash = await self._normalize_era(era)
        return await _sign_and_assemble(
            codec,
            call,
            keypair,
            era=era,
            # Fee quotes and externally supplied proofs already carry their
            # requested nonce. Shield's inner envelope uses the next nonce;
            # replacing it with the current one undercounts compact boundaries.
            nonce=confirmed_nonce + generation_offset if nonce is None else nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=await self.genesis_hash(),
            era_block_hash=era_block_hash,
            signature=signature,
        )

    async def prepare_mldsa_unsigned(
        self,
        call,
        *,
        descriptor: bytes,
        era=None,
        nonce: Optional[int] = None,
        tip=0,
        tip_asset_id=None,
        metadata_hash=None,
    ):
        """Prepare a full-payload versioned request for a post-quantum-capable signer.

        ``nonce`` pins the request's nonce instead of taking the account's next
        index. Only fixed-key (stateless) accounts accept a nonce other than the
        current one, such as ``N + 1`` for a Shield inner extrinsic whose
        carrier is signed at ``N``; a rotating account's inner proof also needs
        the next key generation, which a descriptor cannot authorize. The
        nonce is not reserved: another submission from the account can consume
        it before this request is attached.
        """
        from ..mldsa_signing import prepare_mldsa_extrinsic
        from ..sp_core import Keypair

        public = Keypair.from_hashed_descriptor(bytes(descriptor))
        if public.crypto_type not in PQ_CRYPTO_TYPES:
            raise ValueError("offline post-quantum preparation requires a post-quantum descriptor")
        if nonce is not None and (
            isinstance(nonce, bool) or not isinstance(nonce, int) or nonce < 0
        ):
            raise ValueError("nonce must be a non-negative integer")
        if is_stateless_pq(public):
            snapshot = await self._hashed_snapshot_at(
                public, await self.get_chain_finalised_head(), call=call
            )
            if nonce is not None and nonce < snapshot.nonce:
                raise ValueError(
                    f"nonce {nonce} has already been consumed; the account's "
                    f"finalized nonce is {snapshot.nonce}"
                )
            snapshot = replace(
                snapshot,
                nonce=(
                    nonce
                    if nonce is not None
                    else await self._nonces.next_for(public.ss58_address, use_cache=False)
                ),
            )
        else:
            snapshot = await self.prepare_hashed_snapshot(public, call=call)
            if nonce is not None and nonce != snapshot.nonce:
                raise ValueError(
                    "a rotating post-quantum account signs only at its current on-chain "
                    f"nonce {snapshot.nonce}"
                )
        codec = await self._runtimes.codec_at(snapshot.block_hash)
        era, era_block_hash = (
            await self._normalize_era_at(era, snapshot.block_hash, codec)
            if is_stateless_pq(public)
            else await self._normalize_era(era)
        )
        return prepare_mldsa_extrinsic(
            codec,
            call,
            snapshot,
            era=era,
            genesis_hash=await self.genesis_hash(),
            era_block_hash=era_block_hash,
            tip=tip,
            tip_asset_id=tip_asset_id,
            metadata_hash=metadata_hash,
        )

    async def attach_mldsa_proof(self, prepared, proof):
        from ..mldsa_signing import attach_mldsa_proof
        from ..sp_core import Keypair

        prepared.validate()
        public = Keypair.from_hashed_descriptor(prepared.authority.descriptor)
        if is_stateless_pq(public):
            current = await self._hashed_snapshot_at(
                public,
                await self.get_chain_finalised_head(),
                call=prepared.unsigned.call_data,
            )
            if prepared.authority.nonce < current.nonce:
                raise SubstrateRequestException(
                    "post-quantum transaction nonce has already been consumed"
                )
            current = replace(current, nonce=prepared.authority.nonce)
        else:
            current = await self.prepare_hashed_snapshot(public, call=prepared.unsigned.call_data)
        previous = prepared.authority
        if (current.descriptor, current.generation, current.commitment, current.nonce) != (
            previous.descriptor,
            previous.generation,
            previous.commitment,
            previous.nonce,
        ) or await self.genesis_hash() != prepared.unsigned.genesis_hash:
            raise SubstrateRequestException(
                "post-quantum authority or chain changed since preparation; prepare and sign again"
            )
        codec = await self._runtimes.codec_at(None)
        return attach_mldsa_proof(codec, prepared, proof)

    async def prepare_unsigned(
        self,
        call: Any,
        *,
        address: str,
        crypto_type: int = 1,
        era: Optional[dict | str] = None,
        nonce: Optional[int] = None,
        tip: int = 0,
        tip_asset_id: Optional[int] = None,
        metadata_hash: Optional[bytes] = None,
        pq_migration: bool = False,
    ) -> UnsignedExtrinsic:
        """Build an :class:`UnsignedExtrinsic` for out-of-process signing.

        No key material is touched: the signing account is identified by its
        ``address`` alone (``crypto_type`` declares which scheme's signature
        will come back; a 65-byte signature overrides it). With no ``nonce``
        the account's next index is fetched fresh — never from the pipelining
        cache, since the signature may come back much later.

        ``metadata_hash`` enables the ``CheckMetadataHash`` extension with the
        given RFC-0078 digest, for devices that verify the runtime before
        signing. Pass ``pq_migration=True`` with ``crypto_type`` in
        ``(3, 4, 5, 6, 7, 8)`` to prepare an account-bound PQ migration extrinsic
        for an external PQ signer.
        """
        if pq_migration and crypto_type not in (3, 4, 5, 6, 7, 8):
            raise ValueError("pq_migration=True requires crypto_type in (3, 4, 5, 6, 7, 8)")
        codec = await self._runtimes.codec_at(None)
        if nonce is None:
            nonce = await self._nonces.next_for(address, use_cache=False)
        era, era_block_hash = await self._normalize_era(era)
        return _prepare_extrinsic(
            codec,
            call,
            address=address,
            public_key=bytes.fromhex(_ss58_decode(address, self.ss58_format)),
            crypto_type=crypto_type,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=await self.genesis_hash(),
            era_block_hash=era_block_hash,
            metadata_hash=metadata_hash,
            _pq_migration=pq_migration,
        )

    async def attach_signature(
        self, unsigned: UnsignedExtrinsic, signature: bytes | str
    ) -> SignedExtrinsic:
        """Assemble a submittable extrinsic from a prepared one plus its signature.

        Refuses when the runtime upgraded since preparation: the signature
        covers the old ``spec_version``, so the chain would reject it anyway —
        better to fail here with a reason than at submission with a cryptic
        ``BadProof``.
        """
        from ..mldsa_signing import PreparedMldsaExtrinsic

        if isinstance(unsigned, PreparedMldsaExtrinsic):
            return await self.attach_mldsa_proof(unsigned, signature)
        codec = await self._runtimes.codec_at(None)
        if codec.spec_version != unsigned.spec_version:
            raise SubstrateRequestException(
                f"runtime upgraded since the extrinsic was prepared "
                f"(spec {unsigned.spec_version} -> {codec.spec_version}); "
                "prepare and sign again"
            )
        return _attach_signature(codec, unsigned, signature)

    async def submit_extrinsic(
        self,
        extrinsic: SignedExtrinsic,
        *,
        wait_for_inclusion: bool = False,
        wait_for_finalization: bool = False,
    ) -> InclusionReport:
        """Submit; optionally watch until included/finalized and resolve the outcome."""
        data_hex, extrinsic_hash = extrinsic.data_hex, extrinsic.extrinsic_hash
        signer_address, nonce = extrinsic.signer_address, extrinsic.nonce
        nonce_token = self._nonces.token(signer_address) if signer_address is not None else None
        account_token = (
            self._nonces.account_token(signer_address) if signer_address is not None else None
        )
        receipt_tokens = (
            self._nonces.receipt_tokens(signer_address, nonce)
            if signer_address is not None and nonce is not None
            else (None, None)
        )
        if not (wait_for_inclusion or wait_for_finalization):
            result = await _submit_once(
                lambda: self._session.request("author_submitExtrinsic", [data_hex])
            )
            return InclusionReport(extrinsic_hash=str(result))

        subscription = await _submit_once(
            lambda: self._session.subscribe(
                "author_submitAndWatchExtrinsic",
                [data_hex],
                "author_unwatchExtrinsic",
            )
        )
        block_hash: Optional[str] = None
        finalized = False
        try:
            async for update in subscription:
                landed = watch_status_block(
                    update["result"],
                    wait_for_inclusion=wait_for_inclusion,
                    wait_for_finalization=wait_for_finalization,
                )
                if landed is not None:
                    block_hash, finalized = landed
                    break
        finally:
            await subscription.unsubscribe()

        if block_hash is None:
            raise SubstrateRequestException(
                f"extrinsic watch for {extrinsic_hash} ended without reaching the awaited state"
            )
        report = await self._resolve_inclusion(extrinsic_hash, block_hash, finalized)
        if signer_address is not None and nonce is not None:
            await self._nonces.included(
                signer_address,
                nonce,
                nonce_token,
                finalized=finalized,
                account_token=account_token,
                receipt_tokens=receipt_tokens,
                block_number=report.block_number,
                block_hash=block_hash,
            )
        return report

    async def resolve_extrinsic(
        self, extrinsic_hash: str, block_hash: str, *, finalized: bool = False
    ) -> InclusionReport:
        """Resolve the outcome of an extrinsic already included in ``block_hash``.

        Used to follow a MEV-shielded submission to its decrypted inner
        extrinsic, which the block author includes separately from the carrier
        that was watched. Raises ``ExtrinsicNotFound`` when the block does not
        carry the extrinsic.
        """
        return await self._resolve_inclusion(extrinsic_hash, block_hash, finalized)

    async def _resolve_inclusion(
        self, extrinsic_hash: str, block_hash: str, finalized: bool
    ) -> InclusionReport:
        """Locate the extrinsic in its block and resolve its outcome from events."""
        raw = await self._session.request("chain_getBlock", [block_hash])
        if raw is None:
            # Not ExtrinsicNotFound: an unreadable block is not evidence of absence.
            raise SubstrateRequestException(
                f"block {block_hash} is unavailable; it may have been pruned"
            )
        codec = await self._runtimes.codec_at(block_hash)
        block = raw["block"]
        block_number = int(block["header"]["number"], 16)
        extrinsic_idx: Optional[int] = None
        for idx, extrinsic_hex in enumerate(block.get("extrinsics") or []):
            data = bytes.fromhex(extrinsic_hex.removeprefix("0x"))
            if "0x" + blake2b(data, digest_size=32).hexdigest() == extrinsic_hash:
                extrinsic_idx = idx
                break
        if extrinsic_idx is None:
            # Never fabricate an outcome: with no index, the event filter below
            # would match the block's phase-less system events instead.
            raise ExtrinsicNotFound(
                f"extrinsic {extrinsic_hash} not found in block {block_hash} "
                f"(#{block_number}); the serving node may not have imported it yet"
            )
        events = await self.get_events(block_hash=block_hash)
        triggered = [e for e in events if e.get("extrinsic_idx") == extrinsic_idx]
        outcome = resolve_outcome(triggered, codec)
        return InclusionReport(
            extrinsic_hash=extrinsic_hash,
            finalized=finalized,
            block_hash=block_hash,
            block_number=block_number,
            extrinsic_idx=extrinsic_idx,
            is_success=outcome["is_success"],
            total_fee_amount=outcome["total_fee_amount"],
            weight=outcome["weight"],
            triggered_events=triggered,
            error_message=outcome["error_message"],
        )

    async def _is_mldsa_commitment_unrevealed(
        self, keypair: Any, *, block_hash: Optional[str] = None
    ) -> bool:
        if not getattr(keypair, "is_pq_migration", False):
            return False
        if (
            getattr(keypair, "is_p384_rolling", False)
            or getattr(keypair, "scheme", None) == "slh-dsa-shake-128s"
            or getattr(keypair, "crypto_type", None) not in (3, 5)
        ):
            return False
        stored = await self.query(
            "PqKeys", "PqCommitmentOf", [keypair.ss58_address], block_hash=block_hash
        )
        if not isinstance(stored, dict):
            return False
        alg = stored.get("alg")
        if isinstance(alg, dict):
            alg = next(iter(alg), None)
        return alg in ("MlDsa65", "mlDsa65")

    async def _resolve_transitioned_mldsa_variant(
        self, keypair: Any, *, block_hash: Optional[str] = None
    ) -> Optional[int]:
        """Return 5 (committed) or 3 (revealed) if a rolling wallet transitioned to MlDsa65."""
        if not getattr(keypair, "is_pq_migration", False) or getattr(
            keypair, "is_p384_transition", False
        ):
            return None
        try:
            stored = await self.query(
                "PqKeys", "PqCommitmentOf", [keypair.ss58_address], block_hash=block_hash
            )
        except AttributeError:
            return None
        if isinstance(stored, dict):
            alg = stored.get("alg")
            if isinstance(alg, dict):
                alg = next(iter(alg), None)
            if alg in ("MlDsa65", "mlDsa65"):
                return 5
            return None
        try:
            bound = await self.query(
                "PqKeys", "PqKeyOf", [keypair.ss58_address], block_hash=block_hash
            )
        except AttributeError:
            return None
        if isinstance(bound, dict) and bound.get("public") is not None:
            scheme = bound.get("scheme")
            if isinstance(scheme, dict):
                scheme = next(iter(scheme), None)
            if scheme in ("MlDsa65", "mlDsa65"):
                return 3
        return None

    async def get_shielded_payment_info(
        self,
        call: Any,
        keypair: Keypair,
        *,
        period: int,
        carrier_real: Optional[str] = None,
        carrier_proxy_type: Optional[str] = None,
    ) -> dict:
        """Quote the real carrier tier without signing or disclosing the inner call.

        Dummy proofs have the complete signing envelope's size for every scheme.
        Shield uses the next nonce for the inner transaction and a mortal era for
        both envelopes. Only a zero-filled carrier is sent to the fee RPC.
        ``carrier_real`` quotes ``Proxy.proxy(carrier_real, submit_encrypted)``.
        """

        async def carrier(size: int, **at) -> Any:
            outer = await self.compose_call(
                "MevShield", "submit_encrypted", {"ciphertext": bytes(size)}, **at
            )
            if carrier_real is None:
                return outer
            params = {"real": carrier_real, "force_proxy_type": carrier_proxy_type, "call": outer}
            return await self.compose_call("Proxy", "proxy", params, **at)

        nonce = await self._nonces.next_for(keypair.ss58_address, use_cache=False)
        era = {"period": period}
        if is_stateless_pq(keypair):
            block_hash = await self.get_chain_finalised_head()
            codec = await self._stateless_mldsa_codec(
                block_hash,
                keypair.crypto_type,
                signer_address=keypair.ss58_address,
                call=call,
                pq_outer_signer=self._is_off_curve_pq_outer_signer(keypair),
            )
            era, _ = await self._normalize_era_at(era, block_hash, codec)
            inner = await self._sign_stateless_mldsa(
                call,
                keypair,
                nonce=nonce + 1,
                era=era,
                tip=0,
                tip_asset_id=None,
                signature=bytes(64),
                block_hash=block_hash,
            )
            size = shielded_ciphertext_size(len(inner.data))
            outer = await carrier(size, block_hash=block_hash)
            return await self.get_payment_info(
                outer, keypair, nonce=nonce, era=era, _block_hash=block_hash
            )
        inner_keypair: Any = keypair
        outer_keypair: Any = keypair
        outer_pq_reveal: Optional[bool] = None
        is_p384_transition = getattr(keypair, "is_p384_transition", False) or (
            getattr(keypair, "is_pq_migration", False)
            and getattr(keypair, "crypto_type", None) == 7
        )
        is_p384_rolling = not is_p384_transition and (
            getattr(keypair, "is_p384_rolling", False)
            or (
                getattr(keypair, "is_pq_migration", False)
                and getattr(keypair, "crypto_type", None) == 4
            )
        )
        if is_p384_transition:
            # Outer carrier advances rolling commitment (v4); decrypted inner runs v7 transition.
            outer_keypair = _PqQuoteKeypair(keypair, crypto_type=4, reveal=False)
        elif is_p384_rolling:
            transitioned = await self._resolve_transitioned_mldsa_variant(keypair)
            if transitioned is not None:
                outer_pq_reveal = transitioned == 5
                inner_keypair = _PqQuoteKeypair(keypair, crypto_type=3, reveal=False)
        elif (
            getattr(keypair, "is_pq_migration", False)
            and getattr(keypair, "scheme", None) != "slh-dsa-shake-128s"
            and getattr(keypair, "crypto_type", None) in (3, 5)
        ):
            # When an ML-DSA commitment is unrevealed, outer (nonce) performs the v5 reveal
            # and inner (nonce + 1) runs post-reveal as standard v3.
            outer_pq_reveal = await self._is_mldsa_commitment_unrevealed(keypair)
            inner_keypair = _PqQuoteKeypair(keypair, crypto_type=3, reveal=False)
        inner_placeholder = _fee_placeholder_signature(inner_keypair)
        inner = await self.sign_without_nonce_tracking(
            call, inner_keypair, nonce=nonce + 1, era=era, signature=inner_placeholder
        )
        size = shielded_ciphertext_size(len(inner.data))
        outer = await carrier(size)
        if outer_pq_reveal is not None:
            return await self.get_payment_info(
                outer, outer_keypair, nonce=nonce, era=era, _pq_reveal=outer_pq_reveal
            )
        return await self.get_payment_info(outer, outer_keypair, nonce=nonce, era=era)

    async def get_payment_info(
        self,
        call: Any,
        keypair: Keypair,
        *,
        nonce: Optional[int] = None,
        era: Optional[dict | str] = None,
        _block_hash: Optional[str] = None,
        _pq_reveal: Optional[bool] = None,
    ) -> dict:
        """Fee/weight estimation for a call (no valid signature required)."""
        if nonce is None:
            nonce = await self._nonces.next_for(keypair.ss58_address, use_cache=False)
        if is_stateless_pq(keypair):
            block_hash = _block_hash or await self.get_chain_finalised_head()
            extrinsic = await self._sign_stateless_mldsa(
                call,
                keypair,
                nonce=nonce,
                era=era,
                tip=0,
                tip_asset_id=None,
                signature=bytes(64),
                block_hash=block_hash,
            )
        else:
            block_hash = _block_hash
            effective_keypair: Any = keypair
            if (
                getattr(keypair, "is_pq_migration", False)
                and getattr(keypair, "is_p384_rolling", False)
                and not getattr(keypair, "is_p384_transition", False)
            ):
                if _pq_reveal is not None:
                    effective_keypair = _PqQuoteKeypair(
                        keypair, crypto_type=5 if _pq_reveal else 3, reveal=_pq_reveal
                    )
                else:
                    transitioned = await self._resolve_transitioned_mldsa_variant(
                        keypair, block_hash=block_hash
                    )
                    if transitioned is not None:
                        effective_keypair = _PqQuoteKeypair(
                            keypair, crypto_type=transitioned, reveal=transitioned == 5
                        )
            elif (
                getattr(keypair, "is_pq_migration", False)
                and not getattr(keypair, "is_p384_rolling", False)
                and getattr(keypair, "scheme", None) != "slh-dsa-shake-128s"
                and getattr(keypair, "crypto_type", None) in (3, 5)
            ):
                reveal = (
                    _pq_reveal
                    if _pq_reveal is not None
                    else await self._is_mldsa_commitment_unrevealed(keypair, block_hash=block_hash)
                )
                effective_keypair = _PqQuoteKeypair(
                    keypair, crypto_type=5 if reveal else 3, reveal=reveal
                )
            placeholder = _fee_placeholder_signature(effective_keypair)
            extrinsic = await self.sign_without_nonce_tracking(
                call, effective_keypair, nonce=nonce, era=era, signature=placeholder
            )
        codec = await self._runtimes.codec_at(block_hash)
        length = len(extrinsic.data)
        params_hex = (extrinsic.data + length.to_bytes(4, "little")).hex()
        raw = await self._session.request(
            "state_call", ["TransactionPaymentApi_query_info", params_hex, block_hash]
        )
        return decode_runtime_api_result(
            codec,
            "TransactionPaymentApi",
            "query_info",
            bytes.fromhex(raw.removeprefix("0x")),
        )

    # -- nonces ----------------------------------------------------------------------------------

    async def get_account_next_index(self, address: str, *, use_cache: bool = True) -> int:
        return await self._nonces.next_for(address, use_cache=use_cache)

    async def reserve_nonces(self, address: str, count: int) -> int:
        return await self._nonces.reserve(address, count, managed=True)

    async def _finalized_account_state(self, address: str) -> tuple[int, int]:
        finalized = await self.get_chain_finalised_head()
        if not finalized:
            raise SubstrateRequestException("could not resolve finalized account nonce")
        height = await self.get_block_number(finalized)
        account = await self.query("System", "Account", [address], block_hash=finalized)
        return height, int((account or {}).get("nonce", 0))

    async def _finalized_inclusion_nonce(
        self, address: str, candidates: list[NonceInclusion]
    ) -> FinalizedNonceEvidence:
        finalized_hash = await self.get_chain_finalised_head()
        if not finalized_hash:
            return FinalizedNonceEvidence()
        finalized = await self.get_block_number(finalized_hash)
        orphaned = []
        eligible = (inclusion for inclusion in candidates if inclusion.block_number <= finalized)
        # An unusually deep fork can leave many orphaned receipts. Process a
        # bounded prefix per reservation and remove those confirmed as orphaned.
        for inclusion in islice(eligible, 8):
            canonical_hash = await self._session.request(
                "chain_getBlockHash", [inclusion.block_number]
            )
            if canonical_hash is None:
                continue
            if canonical_hash != inclusion.block_hash:
                orphaned.append(inclusion.block_hash)
                continue
            account = await self.query("System", "Account", [address], block_hash=finalized_hash)
            nonce = int((account or {}).get("nonce", 0))
            return FinalizedNonceEvidence(tuple(orphaned), (inclusion, finalized, nonce))
        return FinalizedNonceEvidence(tuple(orphaned))

    def shield_inner_observer(
        self, address: str, nonce: int
    ) -> Callable[[int, str, bool], Awaitable[None]]:
        token = self._nonces.token(address)
        account_token = self._nonces.account_token(address)
        receipt_tokens = self._nonces.receipt_tokens(address, nonce)

        async def included(block_number: int, block_hash: str, finalized: bool) -> None:
            await self._nonces.included(
                address,
                nonce,
                token,
                finalized=finalized,
                account_token=account_token,
                receipt_tokens=receipt_tokens,
                block_number=block_number,
                block_hash=block_hash,
            )

        return included

    def track_mortal_nonces(self, address: str, first: int, count: int, deadline: int | None):
        return self._nonces.track_mortal_submission(address, first, count, deadline)

    def track_nonce_replacement(self, address: str, nonce: int):
        return self._nonces.track_nonce_replacement(address, nonce)

    def finish_nonce_replacement(self, address, nonce, tracking, deadline, *, rejected: bool):
        self._nonces.finish_nonce_replacement(address, nonce, tracking, deadline, rejected=rejected)

    async def pin_unreserved_nonce(self, address: str, nonce: int) -> bool:
        return await self._nonces.pin_if_unreserved(address, nonce)

    def clear_nonce_cache_for_account(self, address: str) -> None:
        self._nonces.clear(address)

    def release_nonce_reservation(self, address: str, first: int, count: int) -> None:
        self._nonces.release(address, first, count)

    # -- multisig ----------------------------------------------------------------------------------

    def generate_multisig_account(
        self, signatories: list[str], threshold: int, *, account_mode="legacy"
    ) -> MultisigAccount:
        return _multisig_account(
            signatories, threshold, self.ss58_format, account_mode=account_mode
        )

    async def create_multisig_extrinsic(
        self,
        call: Any,
        keypair: Keypair,
        multisig_account: MultisigAccount,
        *,
        max_weight: Optional[dict | int] = None,
        era: Optional[dict] = None,
        nonce: Optional[int] = None,
        expected_timepoint=...,
        expected_spec_version: Optional[int] = None,
        nonce_reserved: bool = False,
    ) -> SignedExtrinsic:
        """One signatory's approval of ``call`` for a multisig account.

        Composes ``Multisig.as_multi`` with the full call (so the opening
        extrinsic embeds the call bytes on-chain), carrying the existing
        timepoint when the operation is already open.
        """
        codec = await self._runtimes.codec_at(None)
        _require_spec_version(codec, expected_spec_version)
        if expected_spec_version is not None:
            _require_spec_version(call, expected_spec_version)
        pending = await self.query(
            "Multisig",
            "Multisigs",
            [multisig_account.ss58_address, "0x" + codec.call_hash(call).hex()],
        )
        maybe_timepoint = pending["when"] if pending else None
        if expected_timepoint is not ... and (
            multisig_account.threshold < 2 or maybe_timepoint != expected_timepoint
        ):
            raise ValueError(
                "Multisig operation no longer matches the requested opening or timepoint; "
                "refusing to sign"
            )
        signer_address = _ss58_encode(bytes(keypair.public_key), self.ss58_format)
        other_signatories = [
            address for address in multisig_account.signatories if address != signer_address
        ]
        function = "as_multi" if multisig_account.threshold > 1 else "as_multi_threshold_1"
        if multisig_account.account_mode == "safe":
            function += "_safe"
        if max_weight is None:
            probe_args: list[dict[str, Any]] = [
                {"name": "other_signatories", "value": other_signatories},
                {"name": "call", "value": call},
            ]
            if multisig_account.threshold > 1:
                probe_args.extend(
                    [
                        {"name": "threshold", "value": multisig_account.threshold},
                        {"name": "maybe_timepoint", "value": maybe_timepoint},
                        {"name": "max_weight", "value": {"ref_time": 0, "proof_size": 0}},
                    ]
                )
            as_multi_probe = {
                "call_module": "Multisig",
                "call_function": function,
                "call_args": probe_args,
            }
            token = _SUDO_CALL_CONTEXT.set(as_multi_probe)
            try:
                payment_info = await self.get_payment_info(call, keypair)
            finally:
                _SUDO_CALL_CONTEXT.reset(token)
            max_weight = payment_info["weight"]
        params = {"other_signatories": other_signatories, "call": call}
        if multisig_account.threshold > 1:
            params.update(
                threshold=multisig_account.threshold,
                maybe_timepoint=maybe_timepoint,
                max_weight=max_weight,
            )
        as_multi = codec.compose_call(
            "Multisig",
            function,
            params,
        )
        # Signing may select a different codec than wrapper composition (including
        # a finalized codec for PQ signers); enforce the same pin on the payload.
        guard = (
            {}
            if expected_spec_version is None
            else {
                "expected_spec_version": expected_spec_version,
            }
        )
        if nonce_reserved:
            guard["nonce_reserved"] = True
        return await self.create_signed_extrinsic(as_multi, keypair, era=era, nonce=nonce, **guard)

    # -- addresses ---------------------------------------------------------------------------------

    def ss58_encode(self, public_key: bytes | str) -> str:
        return _ss58_encode(public_key, self.ss58_format)

    def ss58_decode(self, address: str) -> str:
        return _ss58_decode(address, self.ss58_format)

    def is_valid_ss58_address(self, value: str) -> bool:
        return _is_valid_ss58_address(value, self.ss58_format)

    # -- metadata (codegen) ------------------------------------------------------------------------

    async def metadata_ir(self, block_hash: Optional[str] = None) -> MetadataIR:
        codec = await self._runtimes.codec_at(block_hash)
        return codec.metadata_ir()

    # -- escape hatch ------------------------------------------------------------------------------

    async def rpc_request(self, method: str, params: Optional[list] = None) -> Any:
        """Raw JSON-RPC request; returns the ``result``."""
        return await self._session.request(method, params or [])
