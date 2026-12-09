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
from dataclasses import replace
from functools import partial
from hashlib import blake2b
from itertools import islice
from typing import Any, AsyncIterator, Awaitable, Callable, Optional, TypeVar

from ..mldsa import supports_fixed_profile
from ..sp_core import (
    FALCON_CRYPTO_TYPES,
    PQ_CRYPTO_TYPES,
    PQ_PROFILES,
    REGISTERED_CRYPTO_TYPES,
    is_stateless_pq,
    pq_lengths,
)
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
            # An unsupported or disabled runtime must not consume a local nonce reservation.
            codec = await self._stateless_mldsa_codec(block_hash, keypair.crypto_type)
            _require_spec_version(codec, expected_spec_version)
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
        if keypair.crypto_type in REGISTERED_CRYPTO_TYPES:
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
        if keypair.crypto_type in REGISTERED_CRYPTO_TYPES:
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

    async def _stateless_mldsa_codec(self, block_hash: str, crypto_type: int = 8):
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
        if (
            await self.query("AdminUtils", "HashedAccountsEnabled", block_hash=block_hash)
            is not True
        ):
            raise SubstrateRequestException("post-quantum authorization is disabled on this chain")
        return codec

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
    ):
        if not 0 <= nonce < 2**32 - 1:
            raise ValueError("standard post-quantum nonce is exhausted or invalid")
        block_hash = (
            signing_snapshot.block_hash
            if signing_snapshot is not None
            else block_hash or await self.get_chain_finalised_head()
        )
        codec = await self._stateless_mldsa_codec(block_hash, keypair.crypto_type)
        _require_spec_version(codec, expected_spec_version)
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

    async def _hashed_snapshot_at(self, keypair, block_hash: str) -> HashedSigningSnapshot:
        from ..hashed import descriptor_bytes, raw_bytes

        if not block_hash:
            raise SubstrateRequestException("could not resolve finalized account authority block")
        if is_stateless_pq(keypair):
            await self._stateless_mldsa_codec(block_hash, keypair.crypto_type)
            descriptor = bytes(keypair.hashed_descriptor)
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
        if master_enabled is not True:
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
            raise SubstrateRequestException(
                "hashed account is not registered; fund or swap to its local wallet name "
                "from an existing wallet, or have a sponsor register its public descriptor"
            )
        try:
            if descriptor_bytes(state["descriptor"]) != bytes(keypair.hashed_descriptor):
                raise ValueError("descriptor mismatch")
            generation = int(state["generation"])
            commitment = raw_bytes(state["commitment"])
            confirmed_nonce = int((account or {}).get("nonce", 0))
            if not 0 <= generation < 2**64 - 1 or len(commitment) != (64 if mldsa else 32):
                raise ValueError("invalid generation or commitment")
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
        self, keypair, *, reserve_nonces=False
    ) -> HashedSigningSnapshot:
        """Pin both Shield proofs to finalized authority before signing either."""
        if keypair.crypto_type not in REGISTERED_CRYPTO_TYPES:
            raise ValueError("a signing snapshot requires a hashed account")
        finalized = await self.get_chain_finalised_head()
        if not finalized:
            raise SubstrateRequestException("could not resolve finalized hashed authority")
        snapshot = await self._hashed_snapshot_at(keypair, finalized)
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
            else (await self.get_chain_finalised_head() if mldsa else await self.get_chain_head())
        )
        snapshot = await self._hashed_snapshot_at(keypair, block_hash)
        if signing_snapshot is not None and snapshot != signing_snapshot:
            raise SubstrateRequestException(
                "hashed signing snapshot does not match the pinned account authority"
            )
        generation, commitment, confirmed_nonce = (
            snapshot.generation,
            snapshot.commitment,
            snapshot.nonce,
        )
        if not 0 <= generation < 2**64 - 1 - generation_offset:
            raise SubstrateRequestException("hashed signing generation is exhausted")
        codec = await self._runtimes.codec_at(block_hash)
        _require_spec_version(codec, expected_spec_version)

        if signature is None:
            pending_nonce = await self._nonces.next_for(keypair.ss58_address, use_cache=False)
            if pending_nonce != confirmed_nonce:
                raise SubstrateRequestException(
                    "hashed account has a pending transaction; "
                    "wait for finalization before signing again"
                )
            if nonce is not None and nonce != confirmed_nonce + generation_offset:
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
        tip=0,
        tip_asset_id=None,
        metadata_hash=None,
    ):
        """Prepare a full-payload versioned request for a post-quantum-capable signer."""
        from ..mldsa_signing import prepare_mldsa_extrinsic
        from ..sp_core import Keypair

        public = Keypair.from_hashed_descriptor(bytes(descriptor))
        if public.crypto_type not in PQ_CRYPTO_TYPES:
            raise ValueError("offline post-quantum preparation requires a post-quantum descriptor")
        if is_stateless_pq(public):
            snapshot = await self._hashed_snapshot_at(public, await self.get_chain_finalised_head())
            snapshot = replace(
                snapshot, nonce=await self._nonces.next_for(public.ss58_address, use_cache=False)
            )
        else:
            snapshot = await self.prepare_hashed_snapshot(public)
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
            current = await self._hashed_snapshot_at(public, await self.get_chain_finalised_head())
            if prepared.authority.nonce < current.nonce:
                raise SubstrateRequestException(
                    "post-quantum transaction nonce has already been consumed"
                )
            current = replace(current, nonce=prepared.authority.nonce)
        else:
            current = await self.prepare_hashed_snapshot(public)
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
    ) -> UnsignedExtrinsic:
        """Build an :class:`UnsignedExtrinsic` for out-of-process signing.

        No key material is touched: the signing account is identified by its
        ``address`` alone (``crypto_type`` declares which scheme's signature
        will come back; a 65-byte signature overrides it). With no ``nonce``
        the account's next index is fetched fresh — never from the pipelining
        cache, since the signature may come back much later.

        ``metadata_hash`` enables the ``CheckMetadataHash`` extension with the
        given RFC-0078 digest, for devices that verify the runtime before
        signing.
        """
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
        codec = await self._runtimes.codec_at(block_hash)
        raw = await self._session.request("chain_getBlock", [block_hash])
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
            codec = await self._stateless_mldsa_codec(block_hash, keypair.crypto_type)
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
        inner = await self.sign_without_nonce_tracking(
            call, keypair, nonce=nonce + 1, era=era, signature=bytes(64)
        )
        size = shielded_ciphertext_size(len(inner.data))
        outer = await carrier(size)
        return await self.get_payment_info(outer, keypair, nonce=nonce, era=era)

    async def get_payment_info(
        self,
        call: Any,
        keypair: Keypair,
        *,
        nonce: Optional[int] = None,
        era: Optional[dict | str] = None,
        _block_hash: Optional[str] = None,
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
            block_hash = None
            extrinsic = await self.sign_without_nonce_tracking(
                call, keypair, nonce=nonce, era=era, signature=b"\x00" * 64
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
        if max_weight is None:
            payment_info = await self.get_payment_info(call, keypair)
            max_weight = payment_info["weight"]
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
