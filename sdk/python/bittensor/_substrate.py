"""The chain-access seam: the :class:`Substrate` contract and its RPC backend.

``Substrate`` is the narrow protocol everything above the transport is written
against — the executor, intents, reads, and domain namespaces all take "a
Substrate", never a websocket. :class:`RpcSubstrate` is the production
implementation: a thin async wrapper over the transport's
``SubstrateConnection``, and the only code in the SDK that talks to the
transport directly.

``Client`` constructs an :class:`RpcSubstrate` by default; pass ``substrate=``
to inject any other implementation (an in-memory fake for tests needs no
network at all).
"""

from __future__ import annotations

import asyncio
import contextlib
from dataclasses import replace
from typing import Any, AsyncIterator, Awaitable, Callable, Optional, Protocol, TypedDict, TypeVar

from ._transport import SubstrateConnection
from ._transport.contract import (
    CallBytes,
    HashedSigningSnapshot,
    InclusionReport,
    MultisigAccount,
    SignedExtrinsic,
    UnsignedExtrinsic,
)
from ._transport.errors import (
    ExtrinsicNotFound,
    ExtrinsicSubmissionRejected,
    MaxRetriesExceeded,
    RpcPolicyRejection,
    StateDiscardedError,
    SubstrateRequestException,
)
from ._transport.extrinsics import NonceReplacements
from .balance import Balance
from .error_map import ErrorCode
from .result import (
    BittensorError,
    ChainError,
    ConnectionNotReady,
    ExtrinsicResult,
    RpcConnectionError,
    RpcPolicyError,
    chain_error_from_substrate_request,
)
from .settings import DEFAULT_ERA_PERIOD, SS58_FORMAT, explorer_extrinsic_url
from .sp_core import REGISTERED_CRYPTO_TYPES, is_stateless_pq

T = TypeVar("T")


def _public_rpc_error(error: Exception) -> RpcConnectionError:
    """Translate private transport failures at the public Substrate boundary."""
    if isinstance(error, RpcPolicyRejection):
        return RpcPolicyError(
            str(error),
            status_code=error.status_code,
            retry_after=error.retry_after,
            policy=error.policy,
            reason=error.reason,
        )
    detail = str(error).strip()
    if not detail:
        detail = (
            "the connection timed out without a response"
            if isinstance(error, TimeoutError)
            else "the RPC connection failed without an error detail"
        )
    return RpcConnectionError(detail)


def _public_request_error(error: SubstrateRequestException) -> Exception:
    """Keep endpoint policy metadata; classify other request failures as chain errors."""
    if isinstance(error, (RpcPolicyRejection, MaxRetriesExceeded)):
        return _public_rpc_error(error)
    return chain_error_from_substrate_request(error)


class _SigningRuntime(TypedDict, total=False):
    expected_spec_version: int


class Substrate(Protocol):
    """Anything that can read chain state and submit extrinsics.

    This is the SDK's chain-access contract. Reads take an optional
    ``block_hash`` and return plain decoded values; writes take a composed call
    and a keypair-shaped signer and return a typed :class:`ExtrinsicResult`
    (never a raw receipt). Implementations raise :class:`ChainError` for
    chain-side failures on reads; a failed write is reported through the
    result, not an exception.
    """

    # Display metadata -----------------------------------------------------------

    # netuid -> chain-registered token symbol for this connection, installed by
    # ``Client.connect``. Connection-scoped: two clients on different networks
    # each render their own chain's symbols.
    token_symbols: dict[int, str]

    def balance(self, rao: int, netuid: int = 0) -> Balance:
        """A :class:`Balance` tagged with this connection's token symbol.

        The decode-time factory reads use for subnet-denominated amounts, so a
        value renders with the right symbol no matter how many clients or
        networks the process talks to.
        """
        ...

    # Lifecycle ----------------------------------------------------------------

    async def connect(self) -> None:
        """Open the connection. Idempotent."""
        ...

    async def close(self) -> None:
        """Close the connection and release resources."""
        ...

    # Reads --------------------------------------------------------------------

    async def block_hash(self, block: Optional[int] = None) -> str:
        """Hash of a block number (defaults to the chain head)."""
        ...

    async def chain_type(self) -> str:
        """The node's chain type: ``Live``, ``Development``, ``Local`` or ``Custom``."""
        ...

    async def block_number(self) -> int:
        """Current chain block number."""
        ...

    async def finalized_block_number(self) -> int:
        """Current finalized chain block number."""
        ...

    async def block_time(self) -> float:
        """Seconds per block, detected from the chain."""
        ...

    async def spec_version(self, block_hash: Optional[str] = None) -> int:
        """The connected runtime's ``spec_version``: at the chain head, or in the state
        of ``block_hash``."""
        ...

    async def get_block(
        self, block_number: Optional[int] = None, block_hash: Optional[str] = None
    ) -> Optional[dict]:
        """A block's header and decoded extrinsics (defaults to the chain head)."""
        ...

    async def query(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> Any:
        """Read one storage item, returning its plain decoded value."""
        ...

    async def storage_exists(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> bool:
        """Whether a storage key is present, without applying its default value."""
        ...

    async def map_has_entries(
        self,
        module: str,
        storage_function: str,
        params: list,
        block_hash: Optional[str] = None,
    ) -> bool: ...

    async def query_map(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> list[tuple[Any, Any]]:
        """Read a whole storage map as decoded ``(key, value)`` pairs."""
        ...

    async def query_batch(
        self,
        module: str,
        storage_function: str,
        param_sets: list[list],
        block_hash: Optional[str] = None,
    ) -> list[Any]:
        """Read one storage map for many keys, results in ``param_sets`` order."""
        ...

    async def runtime_call(
        self, api: str, method: str, params: list, block_hash: Optional[str] = None
    ) -> Any:
        """Call a runtime API, returning its plain decoded value."""
        ...

    async def constant(self, module: str, name: str, block_hash: Optional[str] = None) -> Any:
        """Read a pallet constant."""
        ...

    async def decode_scale(self, type_string: str, data: Any) -> Any:
        """Decode SCALE-encoded bytes against the connected runtime's types."""
        ...

    async def decode_commitment_registration(
        self, data: Any, block_hash: Optional[str] = None
    ) -> Any:
        """Decode a channel commitment using its metadata-declared registration type."""
        ...

    def blocks(self, *, finalized: bool = False) -> AsyncIterator[dict]:
        """Stream decoded block headers as they are produced (or finalized)."""
        ...

    async def rpc_request(self, method: str, params: Optional[list] = None) -> Any:
        """Send a raw JSON-RPC request and return its ``result``."""
        ...

    def rpc_subscribe(
        self, method: str, params: Optional[list], unsubscribe_method: str
    ) -> AsyncIterator[Any]:
        """Open a raw JSON-RPC subscription and yield each notification's ``result``."""
        ...

    async def events(self, block_hash: Optional[str] = None) -> list[dict]:
        """Decoded ``System.Events`` records for a block."""
        ...

    # Calls and fees -------------------------------------------------------------

    async def compose(self, call) -> Any:
        """Compose a generated ``(module, function, params)`` call into a chain-ready call."""
        ...

    async def estimate_fee(
        self, call, keypair, *, period: Optional[int] = DEFAULT_ERA_PERIOD
    ) -> Balance:
        """Estimate the fee for a call without submitting it (no signature needed)."""
        ...

    async def estimate_shielded_carrier_fee(
        self,
        call,
        keypair,
        *,
        period: int,
        carrier_real: Optional[str] = None,
        carrier_proxy_type: Optional[str] = None,
    ) -> Balance:
        """Quote a carrier sized from the inner call and complete signing envelope.

        ``carrier_real`` quotes ``Proxy.proxy(carrier_real, submit_encrypted)``.
        """
        ...

    async def estimate_weight(self, call, keypair, *, period: Optional[int] = None) -> dict:
        """The dispatch weight ``{ref_time, proof_size}`` of a call."""
        ...

    async def account_next_index(self, address: str) -> int:
        """Next valid nonce for an account, including transactions in the pool."""
        ...

    # Writes ---------------------------------------------------------------------

    async def mev_next_key(self) -> Optional[tuple[bytes, int]]:
        """The MEV Shield ML-KEM-768 ``NextKey`` and the block it expires at, if active."""
        ...

    async def prepare_hashed_snapshot(
        self, keypair, *, reserve_nonces=False, call: Any = None
    ) -> HashedSigningSnapshot:
        """A finalized authority snapshot for a paired Shield authorization."""
        ...

    async def reserve_nonce_pair(self, address: str) -> int:
        """Reserve consecutive carrier and inner nonces for a Shield submission."""
        ...

    def release_nonce_reservation(self, address: str, first: int, count: int) -> None:
        """Release a known abandoned local reservation without clearing other signers."""
        ...

    async def sign_extrinsic(
        self,
        call,
        keypair,
        *,
        nonce: int,
        period: int,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        hashed_generation_offset: int = 0,
        expected_spec_version: int | None = None,
        shield_nonce_reserved: bool = False,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
    ) -> tuple[bytes, str]:
        """A signed extrinsic's (raw bytes, 0x-hex hash), without submitting.

        ``era_start`` is the block the mortal era counts from (default: the
        finalized head)."""
        ...

    async def find_extrinsic(
        self, extrinsic_hash: str, block_hash: str
    ) -> Optional[ExtrinsicResult]:
        """The resolved outcome of an extrinsic included in a specific block,
        located by its hash, or None when the block does not carry it."""
        ...

    async def prepare(
        self,
        call,
        *,
        address: str,
        crypto_type: int = 1,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        tip: int = 0,
        metadata_hash: Optional[bytes] = None,
        pq_migration: bool = False,
    ) -> UnsignedExtrinsic:
        """An unsigned extrinsic for out-of-process signing (no key material)."""
        ...

    async def prepare_mldsa(
        self,
        call,
        *,
        descriptor: bytes,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        tip: int = 0,
        metadata_hash: Optional[bytes] = None,
    ):
        """A versioned complete-payload request for an ML-DSA-capable offline signer."""
        ...

    async def submit_signature(
        self,
        unsigned: UnsignedExtrinsic,
        signature: bytes | str,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Assemble a prepared extrinsic with its signature and submit it."""
        ...

    async def submit(
        self,
        call,
        keypair,
        *,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
        shield_key_expires_at: Optional[int] = None,
        shield_key: Optional[bytes] = None,
        expected_spec_version: int | None = None,
        shield_nonce_reserved: bool = False,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Sign, submit, and wait for a call, returning a typed result."""
        ...

    async def submit_signed(
        self,
        extrinsic,
        keypair,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Submit an already-signed extrinsic, returning a typed result."""
        ...

    # Multisig ---------------------------------------------------------------------

    def multisig_account(self, signatories: list[str], threshold: int, *, account_mode="legacy"):
        """Derive the deterministic multisig ``MultiAccountId`` for a signer set."""
        ...

    async def submit_multisig(
        self,
        call,
        keypair,
        multisig_account,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
        expected_timepoint=...,
        expected_spec_version: int | None = None,
    ) -> ExtrinsicResult:
        """Record one signatory's approval of ``call`` for a multisig account."""
        ...


class RpcSubstrate:
    def __init__(
        self,
        endpoint: str,
        *,
        fallback_endpoints: Optional[list[str]] = None,
        archive_endpoints: Optional[list[str]] = None,
        retry_forever: bool = False,
    ):
        self.endpoint = endpoint
        self.fallback_endpoints = list(fallback_endpoints or [])
        self.archive_endpoints = [url for url in (archive_endpoints or []) if url != endpoint]
        self.retry_forever = retry_forever
        self._substrate: Optional[SubstrateConnection] = None
        self._archive_substrate: Optional[SubstrateConnection] = None
        self._archive_lock = asyncio.Lock()
        self._block_time: Optional[float] = None
        # netuid -> chain-registered token symbol for THIS connection, installed
        # by ``Client.connect``. Connection-scoped on purpose: two clients on
        # different networks each render their own chain's symbols.
        self.token_symbols: dict[int, str] = {}

    def balance(self, rao: int, netuid: int = 0) -> Balance:
        """A :class:`Balance` tagged with this connection's token symbol.

        The decode-time factory every read should use for subnet-denominated
        amounts, so the value renders with the right symbol regardless of how
        many clients or networks the process talks to. Symbol lookup is a dict
        get against the map fetched once at connect.
        """
        symbol = self.token_symbols.get(netuid) if netuid else None
        return Balance(int(rao), netuid, symbol)

    @property
    def raw(self) -> SubstrateConnection:
        if self._substrate is None:
            raise ConnectionNotReady(
                "Client connection is not open. Use `async with Client(...)` "
                "or call `await client.connect()` first."
            )
        return self._substrate

    def _interface(self, endpoint: str, fallbacks: list[str]) -> SubstrateConnection:
        return SubstrateConnection(
            endpoint,
            ss58_format=SS58_FORMAT,
            fallback_urls=fallbacks,
            retry_forever=self.retry_forever,
        )

    async def connect(self) -> None:
        if self._substrate is not None:
            return
        substrate = self._interface(self.endpoint, self.fallback_endpoints)
        try:
            await substrate.initialize()
        except (SubstrateRequestException, ConnectionError, TimeoutError, OSError) as error:
            with contextlib.suppress(Exception):
                await substrate.close()
            raise _public_rpc_error(error) from error
        self._substrate = substrate

    async def _archive(self) -> Optional[SubstrateConnection]:
        """The lazily-opened archive connection, or None when no archive pool is configured."""
        if not self.archive_endpoints:
            return None
        async with self._archive_lock:
            if self._archive_substrate is None:
                primary, *fallbacks = self.archive_endpoints
                substrate = self._interface(primary, fallbacks)
                try:
                    await substrate.initialize()
                except (SubstrateRequestException, ConnectionError, TimeoutError, OSError) as error:
                    with contextlib.suppress(Exception):
                        await substrate.close()
                    raise _public_rpc_error(error) from error
                self._archive_substrate = substrate
        return self._archive_substrate

    async def _read(self, op: Callable[[SubstrateConnection], Awaitable[T]]) -> T:
        """Run a read against the live connection, normalizing transport errors
        into :class:`ChainError`.

        When the read hits state the (lite) primary node has already pruned, it
        is transparently retried against the archive pool instead of failing
        with "state discarded".
        """
        try:
            try:
                return await op(self.raw)
            except StateDiscardedError:
                archive = await self._archive()
                if archive is None:
                    raise
                return await op(archive)
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error

    async def close(self) -> None:
        if self._substrate is not None:
            await self._substrate.close()
            self._substrate = None
        if self._archive_substrate is not None:
            await self._archive_substrate.close()
            self._archive_substrate = None

    # Reads ------------------------------------------------------------------

    async def block_hash(self, block: Optional[int] = None) -> str:
        if block is None:
            return await self._read(lambda raw: raw.get_chain_head())
        return await self._read(lambda raw: raw.get_block_hash(block))

    async def chain_type(self) -> str:
        kind = await self._read(lambda raw: raw.rpc_request("system_chainType"))
        return kind if isinstance(kind, str) else "Custom"

    async def block_number(self) -> int:
        return await self._read(lambda raw: raw.get_block_number(None))

    async def finalized_block_number(self) -> int:
        return await self._read(lambda raw: raw.get_finalized_block_number())

    async def block_time(self) -> float:
        """Seconds per block, from the chain's ``Aura.SlotDuration`` constant.

        Cached after the first read — a constant can only change with a runtime
        upgrade. 12.0 on mainnet, 0.25 on fast-blocks local chains; the detected
        value is what all timing math (commit-reveal rounds, "retry in ~Ns"
        hints, waits) must use, never a hardcoded block time.
        """
        if self._block_time is None:
            self._block_time = int(await self.constant("Aura", "SlotDuration")) / 1000.0
        return self._block_time

    async def spec_version(self, block_hash: Optional[str] = None) -> int:
        """The connected runtime's ``spec_version``.

        Read from the transport's head codec (TTL-validated against
        ``state_getRuntimeVersion``), so a runtime upgrade mid-session is
        picked up within about a block. With ``block_hash`` it is the runtime in the
        state of that block, which executes the next block.
        """
        return await self._read(lambda raw: raw.runtime_spec_version(block_hash))

    async def get_block(
        self, block_number: Optional[int] = None, block_hash: Optional[str] = None
    ) -> Optional[dict]:
        """A block's header and decoded extrinsics (defaults to the chain head).

        Extrinsics that fail to decode are returned as None entries rather than
        failing the whole block.
        """
        block = await self._read(
            lambda raw: raw.get_block(
                block_hash=block_hash,
                block_number=block_number,
                ignore_decoding_errors=True,
            )
        )
        if block is None:
            return None
        return {"header": block.header, "extrinsics": block.extrinsics}

    async def query(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> Any:
        return await self._read(
            lambda raw: raw.query(module, storage_function, params or [], block_hash)
        )

    async def storage_exists(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> bool:
        return await self._read(
            lambda raw: raw.storage_exists(module, storage_function, params or [], block_hash)
        )

    async def map_has_entries(
        self,
        module: str,
        storage_function: str,
        params: list,
        block_hash: Optional[str] = None,
    ) -> bool:
        return await self._read(
            lambda raw: raw.map_has_entries(module, storage_function, params, block_hash)
        )

    async def query_map(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> list[tuple[Any, Any]]:
        async def op(raw: SubstrateConnection) -> list[tuple[Any, Any]]:
            # Iterate inside the op so pagination follows the same connection
            # the first page came from (matters for the archive retry).
            result = await raw.query_map(module, storage_function, params or [], block_hash)
            return [(_unwrap_key(k), v) async for k, v in result]

        return await self._read(op)

    async def query_batch(
        self,
        module: str,
        storage_function: str,
        param_sets: list[list],
        block_hash: Optional[str] = None,
    ) -> list[Any]:
        """Read the same storage map for many keys in a single RPC round-trip.

        ``param_sets`` is a list of parameter lists (one per key); results are
        returned in the same order. Building the storage keys is local work against
        cached runtime metadata, so only one network request is made.
        """
        if not param_sets:
            return []
        return await self._read(
            lambda raw: raw.query_batch(module, storage_function, param_sets, block_hash)
        )

    async def runtime_call(
        self,
        api: str,
        method: str,
        params: list,
        block_hash: Optional[str] = None,
    ) -> Any:
        return await self._read(lambda raw: raw.runtime_call(api, method, params, block_hash))

    async def constant(self, module: str, name: str, block_hash: Optional[str] = None) -> Any:
        return await self._read(lambda raw: raw.get_constant(module, name, block_hash))

    async def decode_scale(self, type_string: str, data: Any) -> Any:
        """Decode SCALE-encoded bytes (or 0x-hex) against the connected runtime's types.

        e.g. ``decode_scale("Call", call_data_hex)`` recovers the call a
        multisig or timelock carries around, as a plain decoded dict.
        """
        return await self._read(lambda raw: raw.decode_scale(type_string, data))

    async def decode_commitment_registration(
        self, data: Any, block_hash: Optional[str] = None
    ) -> Any:
        return await self._read(lambda raw: raw.decode_commitment_registration(data, block_hash))

    async def blocks(self, *, finalized: bool = False) -> AsyncIterator[dict]:
        """Stream decoded block headers as they are produced (or finalized).

        Yields ``{"header": {...}}`` dicts with the block number as an int.
        Break out of the loop to cancel the underlying subscription.
        """
        try:
            async for header in self.raw.subscribe_heads(finalized=finalized):
                yield {"header": header}
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error

    async def rpc_request(self, method: str, params: Optional[list] = None) -> Any:
        """Send a raw JSON-RPC request and return its ``result``."""
        return await self._read(lambda raw: raw.rpc_request(method, params))

    async def rpc_subscribe(
        self, method: str, params: Optional[list], unsubscribe_method: str
    ) -> AsyncIterator[Any]:
        """Open a raw JSON-RPC subscription and yield each notification's ``result``."""
        try:
            async for item in self.raw.subscribe_rpc(method, params, unsubscribe_method):
                yield item
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error

    async def events(self, block_hash: Optional[str] = None) -> list[dict]:
        """Decoded ``System.Events`` records for a block."""
        return await self._read(lambda raw: raw.get_events(block_hash))

    async def compose(self, call):
        """Compose a generated call, preserving an already-composed call's bytes.

        Helpers such as multisig protection return CallBytes. Reusing those
        exact bytes is essential when collecting approvals for a pinned hash.
        """
        if isinstance(call, CallBytes):
            if call.spec_version != await self.spec_version():
                raise ValueError("runtime changed since call composition; compose and review again")
            return call
        module, function, params = call
        return await self._read(
            lambda raw: raw.compose_call(
                call_module=module, call_function=function, call_params=params
            )
        )

    async def estimate_fee(
        self, call, keypair, *, period: Optional[int] = DEFAULT_ERA_PERIOD
    ) -> Balance:
        """Estimate the fee for a call without submitting it (no signature needed)."""
        era = {"period": period} if period is not None else None
        info = await self._read(lambda raw: raw.get_payment_info(call, keypair, era=era))
        fee = info.get("partial_fee", info.get("partialFee", 0))
        return Balance.from_rao(int(fee))

    async def estimate_shielded_carrier_fee(
        self,
        call,
        keypair,
        *,
        period: int,
        carrier_real: Optional[str] = None,
        carrier_proxy_type: Optional[str] = None,
    ) -> Balance:
        carrier = (
            {}
            if carrier_real is None
            else {"carrier_real": carrier_real, "carrier_proxy_type": carrier_proxy_type}
        )
        info = await self._read(
            lambda raw: raw.get_shielded_payment_info(call, keypair, period=period, **carrier)
        )
        fee = info.get("partial_fee", info.get("partialFee", 0))
        return Balance.from_rao(int(fee))

    async def estimate_weight(self, call, keypair, *, period: Optional[int] = None) -> dict:
        """The dispatch weight ``{ref_time, proof_size}`` of a call, for multisig max_weight."""
        era = {"period": period} if period is not None else None
        info = await self._read(lambda raw: raw.get_payment_info(call, keypair, era=era))
        weight = info.get("weight") or {}
        return {
            "ref_time": int(weight.get("ref_time", 0)),
            "proof_size": int(weight.get("proof_size", 0)),
        }

    async def account_next_index(self, address: str) -> int:
        """Next valid nonce for an account, including transactions in the pool."""
        # Other clients and Shield inner transactions may advance the account.
        # This is a read, not a reservation from the local pipelining cache.
        return await self._read(lambda raw: raw.get_account_next_index(address, use_cache=False))

    # Writes -----------------------------------------------------------------

    async def mev_next_key(self) -> Optional[tuple[bytes, int]]:
        """The MEV Shield ML-KEM-768 ``NextKey`` and its ``NextKeyExpiresAt`` (exclusive),
        read at one block. The key rotates every block."""
        head = await self.block_hash()
        value = await self.query("MevShield", "NextKey", block_hash=head)
        if not value:
            return None
        expires_at = await self.query("MevShield", "NextKeyExpiresAt", block_hash=head)
        if expires_at is None:
            # The pallet sets both together; a key without one cannot be used safely.
            raise ChainError("MEV Shield NextKey has no NextKeyExpiresAt")
        key = bytes.fromhex(value.removeprefix("0x")) if isinstance(value, str) else bytes(value)
        return key, int(expires_at)

    async def prepare_hashed_snapshot(
        self, keypair, *, reserve_nonces=False, call: Any = None
    ) -> HashedSigningSnapshot:
        return await self._read(
            lambda raw: raw.prepare_hashed_snapshot(
                keypair, reserve_nonces=reserve_nonces, call=call
            )
        )

    async def reserve_nonce_pair(self, address: str) -> int:
        return await self._read(lambda raw: raw.reserve_nonces(address, 2))

    def release_nonce_reservation(self, address: str, first: int, count: int) -> None:
        self.raw.release_nonce_reservation(address, first, count)

    async def sign_extrinsic(
        self,
        call,
        keypair,
        *,
        nonce: int,
        period: int,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        hashed_generation_offset: int = 0,
        expected_spec_version: int | None = None,
        shield_nonce_reserved: bool = False,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
    ) -> tuple[bytes, str]:
        """Create a signed extrinsic and return its (raw bytes, 0x-hex hash) without submitting.

        Used to build the inner extrinsic for MEV-shielded submission, which is
        encrypted and carried inside ``MevShield.submit_encrypted``.
        """
        guard: _SigningRuntime = (
            {}
            if expected_spec_version is None
            else {"expected_spec_version": expected_spec_version}
        )
        try:
            if shield_nonce_reserved:
                extrinsic = await self.raw.sign_without_nonce_tracking(
                    call, keypair, nonce=nonce, era=_era(period, era_start, era_start_hash), **guard
                )
            else:
                extrinsic = await self.raw.create_signed_extrinsic(
                    call,
                    keypair,
                    nonce=nonce,
                    era=_era(period, era_start, era_start_hash),
                    hashed_generation_offset=hashed_generation_offset,
                    **guard,
                    **(
                        {"hashed_signing_snapshot": hashed_signing_snapshot}
                        if hashed_signing_snapshot is not None
                        else {}
                    ),
                )
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error
        return extrinsic.data, extrinsic.extrinsic_hash

    async def find_extrinsic(
        self, extrinsic_hash: str, block_hash: str
    ) -> Optional[ExtrinsicResult]:
        """Locate an extrinsic by hash in ``block_hash`` and resolve its outcome.

        Used to follow a MEV-shielded submission to its decrypted inner
        extrinsic, which the block author includes separately from the
        watched carrier. Returns None when the block does not carry it.
        """
        try:
            report = await self.raw.resolve_extrinsic(extrinsic_hash, block_hash)
        except ExtrinsicNotFound:
            return None
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error
        return self._result_from_report(report, True)

    async def submit(
        self,
        call,
        keypair,
        *,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
        shield_key_expires_at: Optional[int] = None,
        shield_key: Optional[bytes] = None,
        expected_spec_version: int | None = None,
        shield_nonce_reserved: bool = False,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Sign, submit, and wait for a call, returning a typed result.

        The nonce is fetched via ``get_account_next_index`` (unless one is passed
        explicitly, as for MEV-shielded submission where the outer/inner nonces must
        be pinned) so the outer/inner nonces of a call are deterministic. Each attempt
        releases only the nonces it reserved on a definite failure, preserving
        other pending submissions, including a Shield transaction's hidden inner.
        A Shield carrier passes ``shield_key_expires_at``; the height and key
        checks must leave time for admission before it is broadcast.
        """
        address = keypair.ss58_address
        shielded = shield_key_expires_at is not None
        stateless = is_stateless_pq(keypair)
        classical = keypair.crypto_type not in REGISTERED_CRYPTO_TYPES
        ordinary_classical = classical and not shielded and hashed_signing_snapshot is None
        reservation = None
        replacement = None
        guard: _SigningRuntime = (
            {}
            if expected_spec_version is None
            else {"expected_spec_version": expected_spec_version}
        )
        will_broadcast = False
        if hashed_signing_snapshot is not None and stateless:
            reservation = (hashed_signing_snapshot.nonce, 2)
        elif shield_nonce_reserved:
            if nonce is None:
                raise ValueError("a Shield nonce reservation requires the carrier nonce")
            reservation = (nonce, 2)
        try:
            tracks_native_nonce = stateless or ordinary_classical
            explicit_nonce = tracks_native_nonce and reservation is None and nonce is not None
            if tracks_native_nonce and reservation is None:
                if nonce is None:
                    nonce = await self.raw.reserve_nonces(address, 1)
                    reservation = (nonce, 1)
                elif await self.raw.pin_unreserved_nonce(address, nonce):
                    reservation = (nonce, 1)
                else:
                    replacement = self.raw.track_nonce_replacement(address, nonce)
            era = _era(period, era_start, era_start_hash) if period is not None else None
            if nonce is not None and (
                shield_nonce_reserved or ordinary_classical or explicit_nonce
            ):
                extrinsic = await self.raw.sign_without_nonce_tracking(
                    call, keypair, nonce=nonce, era=era, **guard
                )
            else:
                extrinsic = await self.raw.create_signed_extrinsic(
                    call,
                    keypair,
                    nonce=nonce,
                    era=era,
                    **guard,
                    **({"nonce_reserved": True} if reservation is not None and stateless else {}),
                    **(
                        {"hashed_signing_snapshot": hashed_signing_snapshot}
                        if hashed_signing_snapshot is not None
                        else {}
                    ),
                )
            expired = shield_key_expires_at is not None and not await self._shield_carrier_has_time(
                shield_key_expires_at, shield_key
            )
            will_broadcast = not expired
        except Exception as error:
            # This includes timing RPC failures after signing. The author RPC
            # has not been called, so the caller can safely release its queue entry.
            try:
                result = self._failed_submit(
                    error,
                    address,
                    reservation=reservation,
                )
            except BittensorError as failure:
                if shielded:
                    failure.submission_not_broadcast = True
                raise
            if shielded:
                result.data["submission_not_broadcast"] = True
            return result
        except BaseException as error:
            # Cancelled during signing or the pre-broadcast checks.
            self._abandon_nonce(address, reservation)
            if shielded:
                error.submission_not_broadcast = True
            raise
        finally:
            if not will_broadcast and replacement is not None and nonce is not None:
                self.raw.finish_nonce_replacement(address, nonce, replacement, None, rejected=True)
        if expired:
            self._abandon_nonce(address, reservation)
            message = (
                "the MEV Shield carrier missed its expected inclusion window; "
                "nothing was broadcast — submit again"
            )
            return ExtrinsicResult(
                success=False,
                message=message,
                error=ChainError(message, "ShieldKeyExpired", ErrorCode.EXPIRED),
                data={"submission_not_broadcast": True},
            )
        result = await self._submit_and_report(
            extrinsic,
            signer_address=address,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
            reservation=reservation,
            pending_replacement=(nonce, replacement)
            if nonce is not None and replacement is not None
            else None,
        )

        if shielded and isinstance(extrinsic, SignedExtrinsic):
            result.data["shield_carrier_extrinsic_hash"] = extrinsic.extrinsic_hash
        return result

    async def _shield_carrier_has_time(
        self, expires_at: int, shield_key: Optional[bytes] = None
    ) -> bool:
        head = await self.block_hash()
        height = await self.raw.get_block_number(head)
        remaining = expires_at - 1 - height
        if remaining not in (1, 2):
            return False
        if shield_key is None:
            return True
        item = "PendingKey" if remaining == 1 else "NextKey"
        value = await self.query("MevShield", item, block_hash=head)
        if value is None:
            return False
        current_key = (
            bytes.fromhex(value.removeprefix("0x")) if isinstance(value, str) else bytes(value)
        )
        return current_key == shield_key

    async def prepare(
        self,
        call,
        *,
        address: str,
        crypto_type: int = 1,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        tip: int = 0,
        metadata_hash: Optional[bytes] = None,
        pq_migration: bool = False,
    ) -> UnsignedExtrinsic:
        """An unsigned extrinsic for out-of-process signing.

        Only the account's *address* is needed — the private key can live on a
        QR-scanned vault device, a Ledger, or another machine entirely. The
        result carries the exact payload bytes to sign plus the Polkadot-JS
        payload JSON; hand the signature to :meth:`submit_signature`.
        """
        try:
            return await self.raw.prepare_unsigned(
                call,
                address=address,
                crypto_type=crypto_type,
                nonce=nonce,
                era={"period": period} if period is not None else None,
                tip=tip,
                metadata_hash=metadata_hash,
                pq_migration=pq_migration,
            )
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error

    async def prepare_mldsa(
        self,
        call,
        *,
        descriptor: bytes,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        tip: int = 0,
        metadata_hash: Optional[bytes] = None,
    ):
        """A versioned complete-payload request for an ML-DSA-capable offline signer.

        ``nonce`` pins the request's nonce (fixed-key accounts only, when it is
        not the current one). ``era_start`` and ``era_start_hash`` pin the
        mortal era's birth block, as :meth:`submit` does, so that two requests
        prepared separately, such as a Shield carrier at ``N`` and its inner
        extrinsic at ``N + 1``, share one era. ``era_start_hash`` must be the
        hash of the era's birth block. Neither applies to an immortal
        (``period=None``) request.
        """
        if period is None and (era_start is not None or era_start_hash is not None):
            raise ValueError("era_start and era_start_hash require a mortal period")
        if era_start_hash is not None and era_start is None:
            raise ValueError("era_start_hash requires era_start")
        return await self.raw.prepare_mldsa_unsigned(
            call,
            descriptor=descriptor,
            era=_era(period, era_start, era_start_hash) if period is not None else None,
            nonce=nonce,
            tip=tip,
            metadata_hash=metadata_hash,
        )

    async def submit_signature(
        self,
        unsigned: UnsignedExtrinsic,
        signature: bytes | str,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Assemble a prepared extrinsic with an externally-produced signature
        and submit it, with the same outcome decoding as :meth:`submit`."""
        try:
            extrinsic = await self.raw.attach_signature(unsigned, signature)
        except SubstrateRequestException as error:
            raise _public_request_error(error) from error
        return await self._submit_and_report(
            extrinsic,
            signer_address=unsigned.address,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
        )

    async def submit_signed(
        self,
        extrinsic: SignedExtrinsic,
        keypair,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Submit an already-signed extrinsic and return a typed result.

        This layer decodes the outcome without re-signing the call or assuming
        ownership of a nonce reserved by its caller.
        """
        return await self._submit_and_report(
            extrinsic,
            signer_address=keypair.ss58_address,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
        )

    async def _submit_and_report(
        self,
        extrinsic: SignedExtrinsic,
        *,
        signer_address: str,
        wait_for_inclusion: bool,
        wait_for_finalization: bool,
        reservation: Optional[tuple[int, int]] = None,
        pending_replacement: tuple[int, NonceReplacements] | None = None,
    ) -> ExtrinsicResult:
        """Submit a signed extrinsic and decode the outcome."""
        tracking = None
        replacement = None
        nonce = getattr(extrinsic, "nonce", None)
        deadline = getattr(extrinsic, "mortal_era_deadline", None)
        if reservation is not None and isinstance(extrinsic, SignedExtrinsic):
            tracking = self.raw.track_mortal_nonces(signer_address, *reservation, deadline)
        elif pending_replacement is not None:
            nonce, replacement = pending_replacement
        elif isinstance(nonce, int):
            replacement = self.raw.track_nonce_replacement(signer_address, nonce)
        rejected = False
        waited = wait_for_inclusion or wait_for_finalization
        track_inner = None
        if tracking is not None and reservation is not None and reservation[1] == 2 and waited:
            track_inner = self.raw.shield_inner_observer(signer_address, reservation[0] + 1)
        handoff = False
        try:
            report = await self.raw.submit_extrinsic(
                extrinsic,
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
            )
        except Exception as error:
            rejected = isinstance(error, ExtrinsicSubmissionRejected)
            return self._failed_submit(
                error,
                signer_address,
                reservation=reservation,
                release_reservation=rejected,
            )
        else:
            result = self._result_from_report(report, waited)
            may_have_inner = result.success or (
                result.error is not None and result.error.name == "CallFiltered"
            )
            if tracking is not None and track_inner is not None and may_have_inner:
                result = replace(
                    result,
                    _finish_shield_receipt=tracking.finish,
                    _record_shield_inner=track_inner,
                )
                handoff = True
            return result
        finally:
            if tracking is not None and not handoff:
                tracking.finish()
            if replacement is not None and isinstance(nonce, int):
                self.raw.finish_nonce_replacement(
                    signer_address, nonce, replacement, deadline, rejected=rejected
                )

    def _abandon_nonce(self, address: str, reservation: Optional[tuple[int, int]]) -> None:
        """Return the nonces of an extrinsic known to be out of the pool."""
        if reservation is not None:
            self.release_nonce_reservation(address, *reservation)

    def _failed_submit(
        self,
        error: Exception,
        signer_address: str,
        *,
        reservation=None,
        release_reservation=True,
    ) -> ExtrinsicResult:
        """Translate a failure between signing and inclusion into the write contract.

        A disconnected submission keeps a potentially pending nonce reserved.
        An external extrinsic has no owned reservation. RPC failures become
        a failed result, with an explicit flag when admission is unknown.
        """
        if release_reservation:
            self._abandon_nonce(signer_address, reservation)
        if isinstance(error, (RpcPolicyRejection, MaxRetriesExceeded)):
            raise _public_rpc_error(error) from error
        if not isinstance(error, SubstrateRequestException):
            raise ChainError(str(error)) from error
        chain_error = chain_error_from_substrate_request(error)
        return ExtrinsicResult(
            success=False,
            message=chain_error.message,
            error=chain_error,
            data={"submission_outcome_unknown": True} if not release_reservation else {},
        )

    def _result_from_report(self, report: InclusionReport, waited: bool) -> ExtrinsicResult:
        """Turn the transport's inclusion report into a typed :class:`ExtrinsicResult`."""
        if not waited:
            return ExtrinsicResult(success=True, message="Submitted (not waiting).")

        extrinsic_id = None
        if report.block_number is not None and report.extrinsic_idx is not None:
            # Index zero-padded to 4 digits, as explorers render it.
            extrinsic_id = f"{report.block_number}-{report.extrinsic_idx:04d}"
        explorer = explorer_extrinsic_url(self.endpoint, extrinsic_id) if extrinsic_id else None
        fee = (
            Balance.from_rao(report.total_fee_amount)
            if report.total_fee_amount is not None
            else None
        )

        if report.is_success:
            return ExtrinsicResult(
                success=True,
                message="Success",
                block_hash=report.block_hash,
                extrinsic_id=extrinsic_id,
                explorer_url=explorer,
                fee=fee,
                events=list(report.triggered_events),
            )

        error_message = report.error_message
        name = None
        if isinstance(error_message, dict):
            name = error_message.get("name")
            text = error_message.get("docs") or error_message.get("name") or str(error_message)
            text = " ".join(text) if isinstance(text, list) else str(text)
        else:
            text = str(error_message)
        return ExtrinsicResult(
            success=False,
            message=text,
            block_hash=report.block_hash,
            extrinsic_id=extrinsic_id,
            explorer_url=explorer,
            fee=fee,
            events=list(report.triggered_events),
            error=ChainError(text, name),
        )

    # Multisig ---------------------------------------------------------------

    def multisig_account(
        self, signatories: list[str], threshold: int, *, account_mode="legacy"
    ) -> MultisigAccount:
        """Derive the deterministic multisig account for a signer set."""
        return self.raw.generate_multisig_account(signatories, threshold, account_mode=account_mode)

    async def submit_multisig(
        self,
        call,
        keypair,
        multisig_account: MultisigAccount,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
        expected_timepoint=...,
        expected_spec_version: int | None = None,
    ) -> ExtrinsicResult:
        """Record one signatory's approval of ``call`` for a multisig account.

        The transport composes ``Multisig.as_multi`` with the full call (so the
        opening extrinsic embeds the call bytes on-chain), carrying the existing
        timepoint when the operation is already open. ``call`` must be a
        composed call (see :meth:`compose`).
        """
        address = keypair.ss58_address
        reservation = None
        try:
            guard = {} if expected_timepoint is ... else {"expected_timepoint": expected_timepoint}
            if expected_spec_version is not None:
                guard["expected_spec_version"] = expected_spec_version
            if is_stateless_pq(keypair) or keypair.crypto_type not in REGISTERED_CRYPTO_TYPES:
                nonce = await self.raw.reserve_nonces(address, 1)
                reservation = (nonce, 1)
                guard["nonce"] = nonce
                guard["era"] = {"period": DEFAULT_ERA_PERIOD}
                guard["nonce_reserved"] = True
            extrinsic = await self.raw.create_multisig_extrinsic(
                call, keypair, multisig_account, **guard
            )
        except BaseException as error:
            self._abandon_nonce(address, reservation)
            if isinstance(error, SubstrateRequestException):
                raise _public_request_error(error) from error
            raise
        return await self._submit_and_report(
            extrinsic,
            signer_address=address,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
            reservation=reservation,
        )


def _era(period: int, era_start: Optional[int], era_start_hash: Optional[str]) -> dict:
    """A mortal era of ``period`` blocks, optionally with a pinned birth hash."""
    era = {"period": period}
    if era_start is not None:
        era["current"] = era_start
    if era_start_hash is not None:
        era["birth_hash"] = era_start_hash
    return era


def _unwrap_key(key):
    """query_map keys arrive as a scalar or a length-1 tuple; normalize to a scalar."""
    if isinstance(key, (tuple, list)) and len(key) == 1:
        return key[0]
    return key
