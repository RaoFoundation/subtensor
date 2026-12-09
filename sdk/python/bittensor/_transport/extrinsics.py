"""Extrinsic construction and outcome resolution.

Signing side: every flow is the same two steps — :func:`prepare_extrinsic`
builds an :class:`UnsignedExtrinsic` (the exact payload bytes plus every field
a signer could need to re-frame them), and :func:`attach_signature` reunites
it with a signature. :func:`create_signed_extrinsic` runs both steps in-process
for the signer shapes the SDK supports: plain sync ``sign``, coroutine ``sign``
(hardware and remote signers), and browser-extension signers exposing
``sign_extrinsic_payload`` (which take a Polkadot-JS ``SignerPayloadJSON``
instead of raw bytes). When signing happens out-of-process (QR / air-gapped
devices), the caller holds the ``UnsignedExtrinsic`` and runs the second step
whenever the signature comes back.

Signers that verify the runtime before signing (Ledger's generic app) expose
``metadata_digest(SigningContext)``; the digest they return is signed into the
payload via the ``CheckMetadataHash`` extension.

Outcome side: the event-walk that turns a block's ``System.Events`` entries
into success/fee/weight/error for one extrinsic, including Bittensor's
MevShield failure events. This is pure logic over decoded events; fetching
lives in the facade.
"""

from __future__ import annotations

import asyncio
import inspect
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from hashlib import blake2b
from typing import Any, Optional
from weakref import WeakValueDictionary

from ..pq_migration import migration_signature_length, migration_transaction_payload
from ..sp_core import (
    CRYPTO_ECDSA,
    CRYPTO_ED25519,
    CRYPTO_SR25519,
    ECDSA_SIGNATURE_LEN,
    ED25519_SIGNATURE_LEN,
    PQ_CRYPTO_TYPES,
    REGISTERED_CRYPTO_TYPES,
    SR25519_SIGNATURE_LEN,
    is_hashed_account_key,
    pq_lengths,
)
from .codec import RuntimeCodec
from .contract import SignedExtrinsic, SigningContext, UnsignedExtrinsic
from .errors import SubstrateRequestException
from .protocols import (
    ExtensionPayloadSigner,
    Keypair,
    MetadataVerifyingSigner,
    UnsignedExtrinsicSigner,
)
from .rpc import RpcSession
from .utils.receipt import (
    dispatch_error_message,
    extract_failure_details,
    extract_fallback_deposit_fee_amount,
    extract_success_weight,
    extract_total_fee_amount,
    is_extrinsic_failure_event,
    is_extrinsic_success_event,
    nested_dispatch_error,
)

IMMORTAL = "00"
HASHED_PROOF_LENGTH = 136
MLDSA_PROOF_LENGTH = 5367

# Shield wire: key hash + KEM length + ML-KEM-768 ciphertext + XChaCha nonce + AEAD tag.
SHIELD_ENCRYPTION_OVERHEAD = 16 + 2 + 1088 + 24 + 16
MAX_SHIELDED_CIPHERTEXT_BYTES = 32768


def shielded_ciphertext_size(extrinsic_size: int) -> int:
    size = extrinsic_size + SHIELD_ENCRYPTION_OVERHEAD
    if size > MAX_SHIELDED_CIPHERTEXT_BYTES:
        raise ValueError(
            f"encrypted transaction exceeds the {MAX_SHIELDED_CIPHERTEXT_BYTES}-byte carrier limit"
        )
    return size


def hashed_proof_length(crypto_type: int) -> int:
    if crypto_type in PQ_CRYPTO_TYPES:
        public_key, signature = pq_lengths(crypto_type)
        return 106 + public_key + signature
    if crypto_type not in REGISTERED_CRYPTO_TYPES:
        raise ValueError("unsupported hashed signing scheme")
    return HASHED_PROOF_LENGTH


@dataclass
class MortalNonce:
    deadline: int | None
    submission_finished: bool = False

    def finish(self) -> None:
        self.submission_finished = True


@dataclass
class NonceReplacements:
    pending: int = 0
    deadline: int = 0
    immortal: bool = False
    original_released: bool = False


@dataclass(frozen=True)
class NonceInclusion:
    nonce: int
    block_number: int
    block_hash: str


@dataclass(frozen=True)
class FinalizedNonceEvidence:
    orphaned_hashes: tuple[str, ...] = ()
    canonical: tuple[NonceInclusion, int, int] | None = None


class NonceCache:
    """Per-account next-nonce cache for pipelined submissions.

    Each reservation reconciles the node's ``account_nextIndex`` with local
    reservations so other clients and Shield inner transactions can advance
    the account while concurrent submissions get distinct consecutive nonces.
    A definitely abandoned submission releases its own reservation. Unknown
    outcomes keep their reservation because the transaction may still be pending.
    """

    _GAP_CLEANUP_INTERVAL = 16

    def __init__(
        self,
        session: RpcSession,
        finalized_account: Callable[[str], Awaitable[tuple[int, int]]] | None = None,
        finalized_height: Callable[[], Awaitable[int]] | None = None,
        finalized_inclusion: Callable[
            [str, list[NonceInclusion]], Awaitable[FinalizedNonceEvidence]
        ]
        | None = None,
    ):
        self._session = session
        self._finalized_account = finalized_account
        self._finalized_height = finalized_height
        self._finalized_inclusion = finalized_inclusion
        self._nonces: dict[str, int] = {}
        # A high-water mark covers consecutive reservations. Ranges record the
        # nonces we skipped or released so a retreating pool nonce can reopen them.
        self._gaps: dict[str, list[range]] = {}
        self._next_gap_cleanup: dict[str, int] = {}
        self._mortal: dict[str, dict[int, MortalNonce]] = {}
        self._replacements: dict[str, dict[int, NonceReplacements]] = {}
        self._tokens: dict[str, object] = {}
        self._account_tokens: dict[str, object] = {}
        self._inclusions: dict[str, dict[str, NonceInclusion]] = {}
        self._next_inclusion_check: dict[str, int] = {}
        self._finalized_inclusions: dict[str, NonceInclusion] = {}
        self._last_reset_block: dict[str, int] = {}
        self._finalized_accounts: dict[str, tuple[int, int]] = {}
        self._reaped_immortal: dict[str, set[int]] = {}
        self._locks: WeakValueDictionary[str, asyncio.Lock] = WeakValueDictionary()

    def _account_lock(self, address: str) -> asyncio.Lock:
        lock = self._locks.get(address)
        if lock is None:
            lock = asyncio.Lock()
            self._locks[address] = lock
        return lock

    async def next_for(self, address: str, *, use_cache: bool = True) -> int:
        if not use_cache:
            return await self._session.request("account_nextIndex", [address])
        return await self.reserve(address)

    async def reserve(self, address: str, count: int = 1, *, managed: bool = False) -> int:
        """Reserve consecutive nonces atomically, optionally owning them through signing."""
        if count < 1:
            raise ValueError("nonce reservation must contain at least one transaction")
        async with self._account_lock(address):
            observed = await self._session.request("account_nextIndex", [address])
            observed = await self._reconcile_inclusion(address, observed)
            reconciled = await self._prune_finalized_gaps(address, observed)
            if reconciled is not None:
                observed = reconciled
            first = self._first_available(address, observed)
            observed = await self._release_expired_mortal_nonces(
                address, observed, range(first, first + count)
            )
            first = self._first_available(address, observed)
            if first > observed and observed in self._reaped_immortal.get(address, ()):
                owner, replacements = self.receipt_tokens(address, observed)
                if (owner is not None and owner.deadline is None and owner.submission_finished) or (
                    replacements is not None and replacements.immortal
                ):
                    raise ValueError(
                        f"nonce {observed} is still reserved by an immortal transaction after "
                        "the account was reaped; reconcile the old submission before retrying "
                        "with an explicit nonce"
                    )
            if any(
                self._nonce_is_reserved(address, nonce) for nonce in range(first, first + count)
            ):
                raise ValueError(
                    "cannot reserve a Shield pair across an abandoned nonce gap; "
                    "submit one ordinary transaction first"
                )
            self._record_reservation(address, first, count)
            if managed:
                self.track_mortal_submission(address, first, count, None)
            return first

    async def _reconcile_inclusion(self, address: str, observed: int) -> int:
        if self._finalized_inclusion is None:
            return observed
        pending = self._inclusions.get(address, {})
        threshold = self._next_inclusion_check.get(address, self._GAP_CLEANUP_INTERVAL)
        compact = len(pending) >= threshold
        if compact:
            self._next_inclusion_check[address] = len(pending) + self._GAP_CLEANUP_INTERVAL
        confirmed = self._finalized_inclusions.get(address)
        may_have_reset = (confirmed is not None and observed <= confirmed.nonce) or any(
            observed <= receipt.nonce for receipt in pending.values()
        )
        if not compact and not may_have_reset:
            return observed
        candidates = list(pending.values())
        if confirmed is not None:
            candidates.append(confirmed)
        candidates.sort(key=lambda receipt: (receipt.block_number, receipt.nonce), reverse=True)
        try:
            evidence = await self._finalized_inclusion(address, candidates)
        except SubstrateRequestException:
            return observed
        for block_hash in evidence.orphaned_hashes:
            pending.pop(block_hash, None)
        if evidence.canonical is None:
            return observed
        inclusion, finalized, finalized_nonce = evidence.canonical
        self._remember_inclusion(self._finalized_inclusions, address, inclusion)
        for block_hash, receipt in tuple(pending.items()):
            if receipt.block_number <= inclusion.block_number:
                pending.pop(block_hash)
        self._next_inclusion_check[address] = len(pending) + self._GAP_CLEANUP_INTERVAL
        return self._reconcile_finalized_account(
            address, observed, finalized, finalized_nonce, inclusion
        )

    @staticmethod
    def _remember_inclusion(
        receipts: dict[str, NonceInclusion], address: str, inclusion: NonceInclusion
    ) -> None:
        previous = receipts.get(address)
        if previous is None or (inclusion.block_number, inclusion.nonce) > (
            previous.block_number,
            previous.nonce,
        ):
            receipts[address] = inclusion

    def _reconcile_finalized_account(
        self,
        address: str,
        observed: int,
        finalized: int,
        finalized_nonce: int,
        inclusion: NonceInclusion | None = None,
    ) -> int:
        previous = self._finalized_accounts.get(address)
        if previous is not None and finalized < previous[0]:
            return observed
        self._finalized_accounts[address] = finalized, finalized_nonce
        observed = max(observed, finalized_nonce)
        consumed_through = inclusion.nonce if inclusion is not None else -1
        consumed_at = inclusion.block_number if inclusion is not None else -1
        if previous is not None:
            previous_height, previous_nonce = previous
            if (
                finalized > previous_height
                and finalized_nonce < previous_nonce
                and previous_nonce - 1 > consumed_through
            ):
                consumed_through = previous_nonce - 1
                consumed_at = previous_height
        if observed > consumed_through:
            return observed
        return self._reopen_reaped_account(
            address,
            observed,
            finalized,
            finalized_nonce,
            consumed_through,
            consumed_at,
        )

    def _reopen_reaped_account(
        self,
        address: str,
        observed: int,
        finalized: int,
        finalized_nonce: int,
        consumed_through: int,
        consumed_at: int,
    ) -> int:
        # The canonical finalized inclusion consumed the old nonce. A lower
        # finalized account nonce means this account was reaped in the meantime.
        # Reopen only the old range and preserve signatures that can still land.
        pending = self._inclusions.get(address, {})
        for block_hash, receipt in tuple(pending.items()):
            if receipt.block_number <= consumed_at:
                pending.pop(block_hash)
        self._next_inclusion_check.pop(address, None)
        self._finalized_inclusions.pop(address, None)
        self._last_reset_block[address] = consumed_at
        self._account_tokens[address] = object()
        owners = self._mortal.get(address, {})
        replacements = self._replacements.get(address, {})
        start = finalized_nonce
        for nonce in sorted(owners.keys() | replacements.keys()):
            if not finalized_nonce <= nonce <= consumed_through:
                continue
            owner = owners.get(nonce)
            replacement = replacements.get(nonce)
            if owner is None and replacement is not None:
                replacement.original_released = True
            deadline = self._reusable_after(address, nonce)
            if (owner is not None and owner.deadline is None) or (
                replacement is not None and replacement.immortal
            ):
                self._reaped_immortal.setdefault(address, set()).add(nonce)
            if deadline is not None and deadline <= finalized:
                owners.pop(nonce, None)
                replacements.pop(nonce, None)
                continue
            if start < nonce:
                self._record_gap(address, start, nonce)
            start = nonce + 1
        if start <= consumed_through:
            self._record_gap(address, start, consumed_through + 1)
        return observed

    def _first_available(self, address: str, observed: int) -> int:
        first = max(observed, self._nonces.get(address, -1) + 1)
        for gap in self._gaps.get(address, ()):
            if gap.stop > observed:
                return min(first, max(observed, gap.start))
        return first

    def _record_reservation(
        self, address: str, first: int, count: int, *, track_skipped: bool = True
    ) -> None:
        end = first + count
        previous_max = self._nonces.get(address, -1)
        if first <= previous_max:
            self._remove_gaps(address, first, end)
        elif track_skipped and first > previous_max + 1:
            self._gaps.setdefault(address, []).append(range(previous_max + 1, first))
        self._nonces[address] = max(end - 1, previous_max)
        self._reaped_immortal.get(address, set()).difference_update(range(first, end))
        self._tokens[address] = object()
        self._account_tokens.setdefault(address, object())

    async def _prune_finalized_gaps(self, address: str, observed: int | None = None) -> int | None:
        if self._finalized_account is None:
            return observed
        prior = self._finalized_accounts.get(address)
        may_have_reset = observed is not None and prior is not None and observed < prior[1]
        threshold = self._next_gap_cleanup.get(address, self._GAP_CLEANUP_INTERVAL)
        if not may_have_reset and self._cleanup_size(address) < threshold:
            return observed
        try:
            finalized_height, finalized_nonce = await self._finalized_account(address)
            if observed is None:
                observed = await self._session.request("account_nextIndex", [address])
        except SubstrateRequestException:
            # This cleanup is opportunistic. Keep the gaps if finality cannot
            # be checked and try again after more ranges accumulate.
            pass
        else:
            if prior is not None and finalized_height < prior[0]:
                return observed
            observed = self._reconcile_finalized_account(
                address, observed, finalized_height, finalized_nonce
            )
            consumed_before = min(finalized_nonce, observed)
            self._remove_gaps(address, 0, consumed_before)
            self._forget_expired_consumed_nonces(address, consumed_before, finalized_height)
        self._next_gap_cleanup[address] = self._cleanup_size(address) + self._GAP_CLEANUP_INTERVAL
        return observed

    def _cleanup_size(self, address: str) -> int:
        return (
            len(self._gaps.get(address, ()))
            + len(self._mortal.get(address, {}))
            + len(self._replacements.get(address, {}))
        )

    def track_mortal_submission(
        self, address: str, first: int, count: int, deadline: int | None
    ) -> MortalNonce:
        tracked = MortalNonce(deadline)
        nonces = self._mortal.setdefault(address, {})
        for nonce in range(first, first + count):
            nonces[nonce] = tracked
        return tracked

    def track_nonce_replacement(self, address: str, nonce: int) -> NonceReplacements | None:
        if not self._nonce_is_reserved(address, nonce):
            return None
        replacements = self._replacements.setdefault(address, {}).get(nonce)
        if replacements is None:
            replacements = NonceReplacements()
            self._replacements[address][nonce] = replacements
        replacements.pending += 1
        return replacements

    def finish_nonce_replacement(
        self,
        address: str,
        nonce: int,
        replacements: NonceReplacements,
        deadline: int | None,
        *,
        rejected: bool,
    ) -> None:
        tracked = self._replacements.get(address, {})
        if tracked.get(nonce) is not replacements:
            return
        replacements.pending -= 1
        if not rejected:
            if deadline is None:
                replacements.immortal = True
            else:
                replacements.deadline = max(replacements.deadline, deadline)
        if not (replacements.pending or replacements.deadline or replacements.immortal):
            tracked.pop(nonce)
            if replacements.original_released and nonce not in self._mortal.get(address, {}):
                self._record_gap(address, nonce, nonce + 1)

    def _forget_expired_consumed_nonces(
        self, address: str, consumed_before: int, finalized_height: int | None
    ) -> None:
        if finalized_height is None:
            return
        owners = self._mortal.get(address, {})
        replacements = self._replacements.get(address, {})
        for nonce in owners.keys() | replacements.keys():
            if nonce >= consumed_before:
                continue
            # The signature may be usable again if the account is reaped.
            deadline = self._reusable_after(address, nonce)
            if deadline is not None and deadline <= finalized_height:
                owners.pop(nonce, None)
                replacements.pop(nonce, None)

    def _reusable_after(self, address: str, nonce: int) -> int | None:
        owner = self._mortal.get(address, {}).get(nonce)
        replacements = self._replacements.get(address, {}).get(nonce)
        deadline = 0
        if owner is not None:
            if not owner.submission_finished or owner.deadline is None:
                return None
            deadline = owner.deadline
        if replacements is not None:
            if (
                replacements.pending
                or replacements.immortal
                or (owner is None and not replacements.original_released)
            ):
                return None
            deadline = max(deadline, replacements.deadline)
        return deadline or None

    async def _release_expired_mortal_nonces(
        self, address: str, observed: int, candidate: range
    ) -> int:
        if self._finalized_height is None:
            return observed
        owners = self._mortal.get(address, {})
        replacements = self._replacements.get(address, {})
        # An unwatched transaction can reap the account without leaving an
        # inclusion receipt. Its reserved nonce may sit below the next candidate.
        deadlines = (
            self._reusable_after(address, nonce)
            for nonce in owners.keys() | replacements.keys()
            if observed <= nonce < candidate.stop
        )
        blocked_until = min(
            (deadline for deadline in deadlines if deadline is not None), default=None
        )
        if blocked_until is None:
            return observed
        try:
            finalized = await self._finalized_height()
            if blocked_until > finalized:
                return observed
            if self._finalized_account is not None:
                account_height, consumed_before = await self._finalized_account(address)
                prior = self._finalized_accounts.get(address)
                if prior is None or account_height >= prior[0]:
                    observed = self._reconcile_finalized_account(
                        address, observed, account_height, consumed_before
                    )
                    self._forget_expired_consumed_nonces(address, consumed_before, account_height)
        except SubstrateRequestException:
            return observed
        for nonce in owners.keys() | replacements.keys():
            deadline = self._reusable_after(address, nonce)
            if nonce >= observed and deadline is not None and deadline <= finalized:
                replacements.pop(nonce, None)
                self.release(address, nonce, 1)
        return observed

    def _remove_gaps(self, address: str, first: int, end: int) -> None:
        gaps = self._gaps.get(address)
        if not gaps:
            return
        remaining = []
        for gap in gaps:
            if gap.stop <= first or gap.start >= end:
                remaining.append(gap)
                continue
            if gap.start < first:
                remaining.append(range(gap.start, first))
            if end < gap.stop:
                remaining.append(range(end, gap.stop))
        if remaining:
            self._gaps[address] = remaining
        else:
            self._gaps.pop(address)

    def pin(self, address: str, nonce: int) -> None:
        """Record the nonce from a caller-managed signing sequence."""
        self._record_reservation(address, nonce, 1, track_skipped=False)

    async def pin_if_unreserved(self, address: str, nonce: int) -> bool:
        """Pin an explicit nonce and report whether the caller owns the pin."""
        async with self._account_lock(address):
            await self._prune_finalized_gaps(address)
            if self._nonce_is_reserved(address, nonce):
                return False
            self._record_reservation(address, nonce, 1)
            self.track_mortal_submission(address, nonce, 1, None)
            return True

    def _nonce_is_reserved(self, address: str, nonce: int) -> bool:
        return nonce <= self._nonces.get(address, -1) and not any(
            nonce in gap for gap in self._gaps.get(address, ())
        )

    def release(self, address: str, first: int, count: int) -> None:
        """Return only an abandoned reservation, preserving concurrent signers."""
        owners = self._mortal.get(address, {})
        replacements = self._replacements.get(address, {})
        for nonce in range(first, first + count):
            owners.pop(nonce, None)
            replacement = replacements.get(nonce)
            if replacement is None:
                self._record_gap(address, nonce, nonce + 1)
            else:
                replacement.original_released = True

    def _record_gap(self, address: str, first: int, end: int) -> None:
        gaps = self._gaps.get(address, ())
        merged = []
        for gap in gaps:
            if gap.stop < first:
                merged.append(gap)
            elif end < gap.start:
                merged.append(range(first, end))
                first, end = gap.start, gap.stop
            else:
                first = min(first, gap.start)
                end = max(end, gap.stop)
        merged.append(range(first, end))
        self._gaps[address] = merged

    def clear(self, address: str) -> None:
        self._nonces.pop(address, None)
        self._gaps.pop(address, None)
        self._next_gap_cleanup.pop(address, None)
        self._mortal.pop(address, None)
        self._replacements.pop(address, None)
        self._tokens.pop(address, None)
        self._account_tokens.pop(address, None)
        self._inclusions.pop(address, None)
        self._next_inclusion_check.pop(address, None)
        self._finalized_inclusions.pop(address, None)
        self._last_reset_block.pop(address, None)
        self._finalized_accounts.pop(address, None)
        self._reaped_immortal.pop(address, None)

    def token(self, address: str) -> object | None:
        return self._tokens.get(address)

    def account_token(self, address: str) -> object | None:
        return self._account_tokens.get(address)

    def receipt_tokens(
        self, address: str, nonce: int
    ) -> tuple[MortalNonce | None, NonceReplacements | None]:
        return (
            self._mortal.get(address, {}).get(nonce),
            self._replacements.get(address, {}).get(nonce),
        )

    async def included(
        self,
        address: str,
        nonce: int,
        token: object | None,
        *,
        finalized: bool = False,
        account_token: object | None = None,
        receipt_tokens: tuple[MortalNonce | None, NonceReplacements | None] = (None, None),
        block_number: int | None = None,
        block_hash: str | None = None,
    ) -> None:
        """Retire consumed reservations without dropping a later pending nonce.

        A reaped account starts again at zero. Keeping a completed high-water
        mark would strand its next transaction in the future pool after refunding.
        Higher reservations (including a Shield inner) must remain protected.
        The token also prevents a late duplicate watch from clearing a new
        reservation after an account was reaped and restarted at nonce zero.
        """
        # Do not clear the high-water mark while reserve() is awaiting an RPC
        # nonce sampled before this inclusion; that response may now be stale.
        async with self._account_lock(address):
            latest = token is not None and self._tokens.get(address) is token
            if block_number is not None and block_number <= self._last_reset_block.get(address, -1):
                return
            if account_token is None:
                if not latest:
                    return
            elif self.account_token(address) is not account_token:
                surviving = self.receipt_tokens(address, nonce)
                if not any(
                    sent is not None and sent is current
                    for sent, current in zip(receipt_tokens, surviving, strict=True)
                ):
                    return
                latest = False
            tracked = self._mortal.get(address) or self._replacements.get(address)
            if tracked and block_number is not None and block_hash is not None:
                receipt = NonceInclusion(nonce, block_number, block_hash)
                if finalized:
                    self._remember_inclusion(self._finalized_inclusions, address, receipt)
                else:
                    pending = self._inclusions.setdefault(address, {})
                    self._remember_inclusion(pending, block_hash, receipt)
            if not latest:
                return
            if finalized:
                self._remove_gaps(address, 0, nonce + 1)
                self._forget_expired_consumed_nonces(address, nonce + 1, block_number)
                self._next_gap_cleanup.pop(address, None)
            # With live signatures, retain evidence for a possible reaping
            # even if this was the last nonce and the receipt is finalized.
            if self._nonces.get(address, -1) <= nonce and not (
                self._mortal.get(address) or self._replacements.get(address)
            ):
                self.clear(address)


def signer_payload_json(
    codec: RuntimeCodec,
    *,
    call: Any,
    address: str,
    era: dict | str,
    nonce: int,
    tip: int,
    tip_asset_id: Optional[int],
    genesis_hash: str,
    era_block_hash: str,
    metadata_hash: Optional[bytes] = None,
) -> dict:
    """The Polkadot-JS ``SignerPayloadJSON`` for browser-extension signers."""
    era_hex = "0x00" if era == IMMORTAL else "0x" + codec.encode_era(era).hex()
    # Numeric fields are big-endian value hex at the field's SCALE width —
    # Polkadot-JS parses hex-string ints as BE numbers (AbstractInt), matching
    # what GenericSignerPayload.toPayload emits. SCALE-compact or LE bytes here
    # make the extension sign different bytes than the SDK assembles (BadProof).
    # ``method`` and ``era`` are raw SCALE hex by the same convention.
    payload: dict[str, Any] = {
        "address": address,
        "blockHash": era_block_hash,
        "genesisHash": genesis_hash,
        "method": "0x" + codec.call_data(call).hex(),
        "nonce": "0x" + nonce.to_bytes(4, "big").hex(),
        "specVersion": "0x" + codec.spec_version.to_bytes(4, "big").hex(),
        "tip": "0x" + tip.to_bytes(16, "big").hex(),
        "transactionVersion": "0x" + codec.transaction_version.to_bytes(4, "big").hex(),
        "era": era_hex,
        "version": codec.extrinsic_version,
    }
    signed_extensions = codec.signed_extension_identifiers()
    if signed_extensions:
        payload["signedExtensions"] = signed_extensions
    if tip_asset_id is not None:
        payload["assetId"] = "0x" + codec.encode_compact(tip_asset_id).hex()
    # Polkadot-JS wire shape: ``mode`` is a plain number and a disabled
    # ``metadataHash`` is null (GenericSignerPayload.toPayload).
    if metadata_hash is not None:
        payload["mode"] = 1
        payload["metadataHash"] = "0x" + metadata_hash.hex()
    elif "CheckMetadataHash" in signed_extensions:
        payload["mode"] = 0
        payload["metadataHash"] = None
    return payload


def prepare_extrinsic(
    codec: RuntimeCodec,
    call: Any,
    *,
    address: str,
    public_key: bytes,
    crypto_type: int,
    era: dict | str,
    nonce: int,
    tip: int = 0,
    tip_asset_id: Optional[int] = None,
    genesis_hash: str,
    era_block_hash: str,
    metadata_hash: Optional[bytes] = None,
    _pq_migration: bool = False,
) -> UnsignedExtrinsic:
    """Build the unsigned extrinsic: the payload plus every field a signer needs.

    Pure local work over the codec — no keys, no network. The result is
    self-contained: it can cross a process boundary (QR display, file export)
    and later be reunited with a signature via :func:`attach_signature`.
    """
    if crypto_type in REGISTERED_CRYPTO_TYPES and not _pq_migration:
        raise ValueError(
            "hashed accounts require live generation synchronization; use the local wallet signer"
        )
    call_data, included_in_extrinsic, included_in_signed_data = codec.signature_payload_parts(
        call,
        era=era,
        nonce=nonce,
        tip=tip,
        tip_asset_id=tip_asset_id,
        genesis_hash=genesis_hash,
        era_block_hash=era_block_hash,
        metadata_hash=metadata_hash,
    )
    payload = call_data + included_in_extrinsic + included_in_signed_data
    if _pq_migration:
        payload = migration_transaction_payload(public_key, payload)
    elif len(payload) > 256 and crypto_type not in (3, 4, 5, 6, 7, 8):
        # Substrate signing convention: oversized payloads are signed by hash.
        payload = blake2b(payload, digest_size=32).digest()
    return UnsignedExtrinsic(
        call_data=call_data,
        address=address,
        public_key=bytes(public_key),
        crypto_type=crypto_type,
        era=era,
        nonce=nonce,
        tip=tip,
        tip_asset_id=tip_asset_id,
        genesis_hash=genesis_hash,
        era_block_hash=era_block_hash,
        spec_version=codec.spec_version,
        transaction_version=codec.transaction_version,
        metadata_hash=metadata_hash,
        payload=payload,
        payload_json=signer_payload_json(
            codec,
            call=call,
            address=address,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=genesis_hash,
            era_block_hash=era_block_hash,
            metadata_hash=metadata_hash,
        ),
        included_in_extrinsic=included_in_extrinsic,
        included_in_signed_data=included_in_signed_data,
        _pq_migration=_pq_migration,
    )


# MultiSignature variant index -> raw signature length.
_SIGNATURE_LENGTHS = {
    CRYPTO_ED25519: ED25519_SIGNATURE_LEN,
    CRYPTO_SR25519: SR25519_SIGNATURE_LEN,
    CRYPTO_ECDSA: ECDSA_SIGNATURE_LEN,
}


def _normalize_signature(signature: bytes | str, default_version: int) -> tuple[bytes, int]:
    """(raw signature, signature version).

    Raw signatures are 64 bytes for ed25519/sr25519 and 65 bytes for ecdsa
    (MultiSignature variant 2). A signature one byte longer than its variant's
    raw length carries that variant in its first byte (the MultiSignature
    convention extensions and hardware devices return); otherwise the signer's
    crypto type is used. A 65-byte signature is therefore raw ecdsa when the
    signer is ecdsa, and version-prefixed ed25519/sr25519 otherwise. Any other
    shape is passed through as before; the chain rejects it as invalid.
    """
    if isinstance(signature, str):
        signature = bytes.fromhex(signature.removeprefix("0x"))
    signature = bytes(signature)
    if len(signature) == _SIGNATURE_LENGTHS.get(default_version):
        return signature, default_version
    if signature:
        version = signature[0]
        if len(signature) - 1 == _SIGNATURE_LENGTHS.get(version):
            return signature[1:], version
    # Unrecognized shape: keep the legacy handling; don't raise an error
    # and just return the raw signature unchanged.
    return signature, default_version


_PQ_VARIANTS = (3, 4, 5, 6, 7, 8)
_PQ_P384_ROLLING_LEN = 49 + 96 + 32
_PQ_P384_TRANSITION_LEN = 49 + 96 + 1 + 32
_PQ_MLDSA_RAW_LEN = 3309
_PQ_MLDSA_REVEAL_BODY_LEN = 1953 + 3312
_PQ_SLH_RAW_LEN = 7856
_PQ_MLDSA_44_RAW_LEN = 2420


def _strip_pq_variant_prefix(signature: bytes, default_version: int) -> tuple[bytes, int]:
    """Accept an optional leading MultiSignature variant byte for external PQ signers."""
    if not signature:
        return signature, default_version
    prefix = signature[0]
    if prefix not in _PQ_VARIANTS:
        return signature, default_version
    body_len = len(signature) - 1
    expected_lengths = {
        3: (_PQ_MLDSA_RAW_LEN, 32 + _PQ_MLDSA_RAW_LEN),
        4: (_PQ_P384_ROLLING_LEN,),
        5: (_PQ_MLDSA_REVEAL_BODY_LEN, 32 + _PQ_MLDSA_REVEAL_BODY_LEN),
        6: (_PQ_SLH_RAW_LEN, 32 + _PQ_SLH_RAW_LEN),
        7: (_PQ_P384_TRANSITION_LEN,),
        8: (_PQ_MLDSA_44_RAW_LEN, 32 + _PQ_MLDSA_44_RAW_LEN),
    }
    if body_len in expected_lengths[prefix]:
        return signature[1:], prefix
    return signature, default_version


def attach_signature(
    codec: RuntimeCodec,
    unsigned: UnsignedExtrinsic,
    signature: bytes | str,
) -> SignedExtrinsic:
    """Assemble the submittable extrinsic from an unsigned one plus a signature.

    The second half of :func:`prepare_extrinsic`: the signature may come from
    anywhere — an in-process keypair, an extension, a QR round-trip. The call
    is spliced back in from its raw bytes, so nothing needs re-composing.
    """
    signature, signature_version = _normalize_signature(signature, unsigned.crypto_type)
    if unsigned._pq_migration:
        signature, signature_version = _strip_pq_variant_prefix(signature, signature_version)
    if signature_version in _PQ_VARIANTS and not unsigned._pq_migration:
        raise ValueError("hashed accounts require the synchronized local wallet signing path")
    if unsigned._pq_migration:
        if signature_version not in _PQ_VARIANTS:
            raise ValueError("PQ migration requires a supported signature variant")
        if signature_version == 4 and len(signature) != _PQ_P384_ROLLING_LEN:
            raise ValueError(
                "P-384 rolling signature must contain pubkey, r||s, and next commitment"
            )
        if signature_version == 7 and len(signature) != _PQ_P384_TRANSITION_LEN:
            raise ValueError(
                "P-384 rolling transition signature must contain pubkey, r||s, next_alg, "
                "and next commitment"
            )
        if signature_version == 3:
            if len(signature) == _PQ_MLDSA_RAW_LEN:
                pass
            elif len(signature) == 32 + _PQ_MLDSA_RAW_LEN and signature[:32] == unsigned.public_key:
                signature = signature[32:]
            else:
                raise ValueError(
                    "PQ migration signature must contain the linked account and ML-DSA-65 fields"
                )
        elif signature_version == 5:
            if len(signature) == _PQ_MLDSA_REVEAL_BODY_LEN:
                signature = unsigned.public_key + signature
            elif (
                len(signature) != 32 + _PQ_MLDSA_REVEAL_BODY_LEN
                or signature[:32] != unsigned.public_key
            ):
                raise ValueError(
                    "PQ migration signature must contain the linked account and ML-DSA-65 fields"
                )
        if signature_version == 6:
            if len(signature) == _PQ_SLH_RAW_LEN:
                pass
            elif (
                len(signature) == migration_signature_length("slh-dsa-shake-128s")
                and signature[:32] == unsigned.public_key
            ):
                signature = signature[32:]
            else:
                raise ValueError(
                    "SLH migration signature must contain the linked account and signature"
                )
            encoder = codec.encode_slh_pq_migration_extrinsic
        elif signature_version == 8:
            if len(signature) == _PQ_MLDSA_44_RAW_LEN:
                pass
            elif (
                len(signature) == 32 + _PQ_MLDSA_44_RAW_LEN
                and signature[:32] == unsigned.public_key
            ):
                signature = signature[32:]
            else:
                raise ValueError(
                    "ML-DSA-44 migration signature must contain the linked account and signature"
                )
            encoder = codec.encode_ml_dsa_44_pq_migration_extrinsic
        else:
            encoder = codec.encode_pq_commitment_extrinsic
    else:
        encoder = codec.encode_signed_extrinsic
    data, extrinsic_hash = encoder(
        unsigned.call_data,
        public_key=unsigned.public_key,
        signature=signature,
        signature_version=signature_version,
        era=unsigned.era,
        nonce=unsigned.nonce,
        tip=unsigned.tip,
        tip_asset_id=unsigned.tip_asset_id,
        metadata_hash_enabled=unsigned.metadata_hash is not None,
    )
    return SignedExtrinsic(
        data=data,
        extrinsic_hash=extrinsic_hash,
        signer_address=unsigned.address,
        nonce=unsigned.nonce,
        mortal_era_deadline=_mortal_era_deadline(unsigned.era),
    )


def _mortal_era_deadline(era: dict | str) -> int | None:
    if not isinstance(era, dict) or "current" not in era or "phase" in era:
        return None
    # Encoding rounds the period to a power of two and may quantize the
    # birth block down. Current + period is an upper bound.
    period = int(era["period"])
    normalized_period = min(65536, max(4, 1 << max(0, period - 1).bit_length()))
    return int(era["current"]) + normalized_period


async def resolve_metadata_hash(
    codec: RuntimeCodec, keypair: Any, genesis_hash: str
) -> Optional[bytes]:
    """The CheckMetadataHash digest this signer requires, or None.

    Signers that verify the runtime before signing match
    :class:`MetadataVerifyingSigner` (sync or async); everything they need to
    compute the RFC-0078 digest is in the context.
    """
    if not isinstance(keypair, MetadataVerifyingSigner):
        return None
    digest = keypair.metadata_digest(
        SigningContext(
            metadata_bytes=codec.metadata_bytes,
            spec_version=codec.spec_version,
            spec_name=codec.spec_name,
            transaction_version=codec.transaction_version,
            ss58_format=codec.ss58_format,
            genesis_hash=genesis_hash,
        )
    )
    if inspect.isawaitable(digest):
        digest = await digest
    return bytes(digest) if digest is not None else None


async def create_signed_extrinsic(
    codec: RuntimeCodec,
    call: Any,
    keypair: Keypair,
    *,
    era: dict | str,
    nonce: int,
    tip: int = 0,
    tip_asset_id: Optional[int] = None,
    genesis_hash: str,
    era_block_hash: str,
    signature: Optional[bytes | str] = None,
) -> SignedExtrinsic:
    """Sign ``call`` and assemble the extrinsic: prepare, sign, attach.

    ``era`` must already be normalized ("00" or a dict containing ``current``).
    ``signature`` short-circuits signing (externally-signed or fee-estimation
    paths); a 65-byte value carries the signature version in its first byte.
    """
    if is_hashed_account_key(keypair):
        return create_hashed_extrinsic(
            codec,
            call,
            keypair,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=genesis_hash,
            era_block_hash=era_block_hash,
            proof=signature,
        )
    public_key = keypair.public_key
    assert public_key is not None
    is_pq = getattr(keypair, "is_pq_migration", False)
    if signature is not None:
        # No signing happens, so skip building the payloads entirely — fee
        # estimation runs this path for every quote.
        signature, signature_version = _normalize_signature(signature, keypair.crypto_type)
        if not is_pq:
            if signature_version in (3, 4, 5, 6, 7, 8):
                raise ValueError(
                    "hashed accounts require the synchronized local wallet signing path"
                )
            encoder = codec.encode_signed_extrinsic
        else:
            if signature_version not in (3, 4, 5, 6, 7, 8):
                raise ValueError("PQ migration requires a supported signature variant")
            if signature_version == 4 and len(signature) != 49 + 96 + 32:
                raise ValueError(
                    "P-384 rolling signature must contain pubkey, r||s, and next commitment"
                )
            if signature_version == 7 and len(signature) != 49 + 96 + 1 + 32:
                raise ValueError(
                    "P-384 rolling transition signature must contain pubkey, r||s, next_alg, "
                    "and next commitment"
                )
            if signature_version in (3, 5):
                expected = 32 + (3309 if signature_version == 3 else 1954 + 3311)
                if len(signature) != expected or signature[:32] != bytes(public_key):
                    raise ValueError("invalid ML-DSA migration signature placeholder")
                if signature_version == 3:
                    signature = signature[32:]
            encoder = codec.encode_pq_commitment_extrinsic
            if signature_version == 6:
                if len(signature) != migration_signature_length("slh-dsa-shake-128s") or signature[
                    :32
                ] != bytes(public_key):
                    raise ValueError("invalid SLH migration signature placeholder")
                signature = signature[32:]
                encoder = codec.encode_slh_pq_migration_extrinsic
            elif signature_version == 8:
                if len(signature) != 32 + _PQ_MLDSA_44_RAW_LEN or signature[:32] != bytes(
                    public_key
                ):
                    raise ValueError("invalid ML-DSA-44 migration signature placeholder")
                signature = signature[32:]
                encoder = codec.encode_ml_dsa_44_pq_migration_extrinsic
        data, extrinsic_hash = encoder(
            call,
            public_key=bytes(public_key),
            signature=signature,
            signature_version=signature_version,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
        )
        return SignedExtrinsic(
            data=data,
            extrinsic_hash=extrinsic_hash,
            signer_address=keypair.ss58_address,
            nonce=nonce,
        )
    unsigned = prepare_extrinsic(
        codec,
        call,
        address=keypair.ss58_address,
        public_key=bytes(public_key),
        crypto_type=keypair.crypto_type,
        era=era,
        nonce=nonce,
        tip=tip,
        tip_asset_id=tip_asset_id,
        genesis_hash=genesis_hash,
        era_block_hash=era_block_hash,
        metadata_hash=await resolve_metadata_hash(codec, keypair, genesis_hash),
        _pq_migration=is_pq,
    )
    return attach_signature(codec, unsigned, await sign_unsigned(unsigned, keypair))


def create_hashed_extrinsic(
    codec: RuntimeCodec,
    call: Any,
    keypair: Any,
    *,
    era: dict | str,
    nonce: int,
    tip: int,
    tip_asset_id: Optional[int],
    genesis_hash: str,
    era_block_hash: str,
    proof: Optional[bytes | str] = None,
) -> SignedExtrinsic:
    """Sign a direct v4 call with rotation data in its standard raw signer address."""
    account = bytes(keypair.public_key)
    if len(account) != 32:
        raise ValueError("hashed account IDs must contain exactly 32 bytes")
    call_data = codec.call_data(call)
    if proof is None:
        _, extra, additional = codec.signature_payload_parts(
            call_data,
            era=era,
            nonce=nonce,
            tip=tip,
            tip_asset_id=tip_asset_id,
            genesis_hash=genesis_hash,
            era_block_hash=era_block_hash,
        )
        # V1 binds and hashes the address; v2 signs the domain/header/full
        # payload in pure ML-DSA mode. Neither uses the 256-byte shortcut.
        proof = bytes(keypair.sign_hashed(call_data + extra + additional))
    elif isinstance(proof, str):
        proof = bytes.fromhex(proof.removeprefix("0x"))
    if len(proof) != hashed_proof_length(keypair.crypto_type):
        raise ValueError(
            "hashed authorization requires a complete "
            f"{hashed_proof_length(keypair.crypto_type)}-byte rotation proof"
        )
    data, extrinsic_hash = codec.encode_signed_extrinsic(
        call_data,
        public_key=account,
        signature=proof,
        signature_version=keypair.crypto_type,
        era=era,
        nonce=nonce,
        tip=tip,
        tip_asset_id=tip_asset_id,
    )
    return SignedExtrinsic(
        data=data,
        extrinsic_hash=extrinsic_hash,
        signer_address=keypair.ss58_address,
        nonce=nonce,
        mortal_era_deadline=_mortal_era_deadline(era),
    )


async def sign_unsigned(unsigned: UnsignedExtrinsic, keypair: Any) -> bytes:
    """Obtain a signature for a prepared extrinsic from an in-process signer.

    Dispatches on the signer's shape: :class:`UnsignedExtrinsicSigner` (takes
    the whole prepared extrinsic — hardware clear-signing),
    :class:`ExtensionPayloadSigner` (takes the Polkadot-JS payload JSON) when
    matched, else ``sign`` over the raw payload bytes; any may be a coroutine.
    """
    if isinstance(keypair, UnsignedExtrinsicSigner):
        signed = keypair.sign_unsigned_extrinsic(unsigned)
        if inspect.isawaitable(signed):
            signed = await signed
        assert isinstance(signed, bytes)
        return signed
    if isinstance(keypair, ExtensionPayloadSigner):
        result = keypair.sign_extrinsic_payload(unsigned.payload_json)
        if inspect.isawaitable(result):
            result = await result
        signature_hex = result.get("signature") if isinstance(result, dict) else None
        if not isinstance(signature_hex, str):
            raise ValueError("extension signer did not return a signature")
        return bytes.fromhex(signature_hex.removeprefix("0x"))
    signed = keypair.sign(unsigned.payload)
    if inspect.isawaitable(signed):
        signed = await signed
    assert isinstance(signed, bytes)
    return signed


# Terminal transaction-pool statuses that mean the extrinsic will not be
# included from this submission.
_FATAL_WATCH_STATUSES = ("usurped", "retracted", "finalitytimeout", "dropped", "invalid")


def watch_status_block(
    status: Any, *, wait_for_inclusion: bool, wait_for_finalization: bool
) -> Optional[tuple[str, bool]]:
    """Interpret one ``author_submitAndWatchExtrinsic`` status update.

    Returns ``(block_hash, finalized)`` when the update is the terminal state
    the caller is waiting for, ``None`` when the watch should continue, and
    raises for statuses that mean the extrinsic is out of the running.
    """
    if isinstance(status, str):
        status = {status: None}
    normalized = {key.lower(): value for key, value in status.items()}
    for fatal in _FATAL_WATCH_STATUSES:
        if fatal in normalized:
            raise SubstrateRequestException(f"Extrinsic {fatal}: {status}")
    if "finalized" in normalized and wait_for_finalization:
        return normalized["finalized"], True
    if "inblock" in normalized and wait_for_inclusion and not wait_for_finalization:
        return normalized["inblock"], False
    return None


def resolve_outcome(extrinsic_events: list[dict], codec: RuntimeCodec) -> dict:
    """Success/fee/weight/error for one extrinsic from its triggered events.

    Returns ``{"is_success", "total_fee_amount", "weight", "error_message"}``.
    The fee is ``TransactionPayment.TransactionFeePaid`` when present, else the
    sum of Treasury/Balances deposits (older runtimes). Failures come from
    ``System.ExtrinsicFailed``, Bittensor's MevShield rejection events, or a
    nested ``Err`` inside Sudo/Proxy/Multisig wrapper events (those wrappers
    still emit ``System.ExtrinsicSuccess`` when only the inner call fails).
    Module errors are resolved to their metadata name/docs.
    """
    total_fee, has_fee_paid_event = extract_total_fee_amount(extrinsic_events)
    is_success: Optional[bool] = None
    weight: Any = None
    error_message: Optional[dict] = None
    possible_success = False

    for event in extrinsic_events:
        if is_extrinsic_success_event(event):
            possible_success = True
            weight = extract_success_weight(event)
        elif is_extrinsic_failure_event(event):
            possible_success = False
            is_success = False
            details = extract_failure_details(event)
            if details["has_weight"]:
                weight = details["weight"]
            if details["error_message"] is not None:
                error_message = details["error_message"]
                continue
            error_message = dispatch_error_message(details["dispatch_error"], codec)
        elif not has_fee_paid_event:
            total_fee += extract_fallback_deposit_fee_amount(event)

    # Outer ExtrinsicSuccess with a nested wrapper Err is still a failure.
    if possible_success and error_message is None:
        nested_error = nested_dispatch_error(extrinsic_events)
        if nested_error is not None:
            possible_success = False
            is_success = False
            error_message = dispatch_error_message(nested_error, codec)

    if possible_success and error_message is None:
        is_success = True
    return {
        "is_success": bool(is_success),
        "total_fee_amount": total_fee,
        "weight": weight,
        "error_message": error_message,
    }
