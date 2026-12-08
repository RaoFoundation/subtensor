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
from hashlib import blake2b
from typing import Any, Optional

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


class NonceCache:
    """Per-account next-nonce cache for pipelined submissions.

    Each reservation reconciles the node's ``account_nextIndex`` with local
    reservations so other clients and Shield inner transactions can advance
    the account while concurrent submissions get distinct consecutive nonces.
    A definitely abandoned submission releases its own reservation. Unknown
    outcomes keep their reservation because the transaction may still be pending.
    """

    def __init__(self, session: RpcSession):
        self._session = session
        self._nonces: dict[str, int] = {}
        self._released: dict[str, set[int]] = {}
        self._tokens: dict[str, object] = {}
        self._lock = asyncio.Lock()

    async def next_for(self, address: str, *, use_cache: bool = True) -> int:
        if not use_cache:
            return await self._session.request("account_nextIndex", [address])
        return await self.reserve(address)

    async def reserve(self, address: str, count: int = 1) -> int:
        """Reserve consecutive nonces atomically, including a Shield pair."""
        if count < 1:
            raise ValueError("nonce reservation must contain at least one transaction")
        async with self._lock:
            observed = await self._session.request("account_nextIndex", [address])
            released = self._released.get(address, set())
            released.difference_update(nonce for nonce in tuple(released) if nonce < observed)
            if released:
                first = min(released)
                last = self._nonces.get(address, -1)
                if any(
                    nonce not in released and nonce <= last for nonce in range(first, first + count)
                ):
                    raise ValueError(
                        "cannot reserve a Shield pair across an abandoned nonce gap; "
                        "submit one ordinary transaction first"
                    )
                released.difference_update(range(first, first + count))
                self._nonces[address] = max(last, first + count - 1)
                self._tokens[address] = object()
                return first
            first = max(observed, self._nonces.get(address, -1) + 1)
            self._nonces[address] = first + count - 1
            self._tokens[address] = object()
            return first

    def pin(self, address: str, nonce: int) -> None:
        """Record an explicitly-chosen nonce as the account's latest."""
        self._nonces[address] = max(nonce, self._nonces.get(address, -1))
        self._tokens[address] = object()
        self._released.get(address, set()).discard(nonce)

    def release(self, address: str, first: int, count: int) -> None:
        """Return only an abandoned reservation, preserving concurrent signers."""
        self._released.setdefault(address, set()).update(range(first, first + count))

    def clear(self, address: str) -> None:
        self._nonces.pop(address, None)
        self._released.pop(address, None)
        self._tokens.pop(address, None)

    def token(self, address: str) -> object | None:
        return self._tokens.get(address)

    async def included(self, address: str, nonce: int, token: object | None) -> None:
        """Retire consumed reservations without dropping a later pending nonce.

        A reaped account starts again at zero. Keeping a completed high-water
        mark would strand its next transaction in the future pool after refunding.
        Higher reservations (including a Shield inner) must remain protected.
        The token also prevents a late duplicate watch from clearing a new
        reservation after an account was reaped and restarted at nonce zero.
        """
        # Do not clear the high-water mark while reserve() is awaiting an RPC
        # nonce sampled before this inclusion; that response may now be stale.
        async with self._lock:
            if token is None or self._tokens.get(address) is not token:
                return
            if self._nonces.get(address, -1) <= nonce:
                self.clear(address)
            else:
                released = self._released.get(address, set())
                released.difference_update(value for value in tuple(released) if value <= nonce)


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
    )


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
