"""Proof-of-personhood attestation intents."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from typing import Any, Optional

from .._generated import calls
from ..balance import Balance
from ..reads.personhood import parse_stored_attestation
from ..receiving import parse_recipient
from ..result import BittensorError
from .base import Intent, IntentPreflight
from .registry import register

_ZERO_PERSON_ID = b"\x00" * 32


def _normalize_person_id(value: str) -> str:
    """Validate and normalize a 32-byte non-zero hex person_id to lowercase 0x-hex."""
    raw_hex = value.strip()
    if raw_hex.startswith(("0x", "0X")):
        raw_hex = raw_hex[2:]
    try:
        raw = bytes.fromhex(raw_hex)
    except ValueError as err:
        raise BittensorError(f"person_id must be 32-byte hex: {value!r}") from err
    if len(raw) != 32:
        raise BittensorError(f"person_id must be 32 bytes (64 hex chars), got {len(raw)} bytes")
    if raw == _ZERO_PERSON_ID:
        raise BittensorError("person_id must be non-zero")
    return "0x" + raw.hex()


def _resolve_account(address: str) -> str:
    return parse_recipient(address).account


async def _remove_preflight(
    preview: IntentPreflight,
    substrate,
    attester: str,
    coldkey: str,
    *,
    reverse_op: str,
) -> IntentPreflight:
    block_hash = await substrate.block_hash()
    existing = await substrate.query("Personhood", "Attestations", [attester, coldkey], block_hash)
    if existing is None:
        reverse = (
            await substrate.query("Personhood", "Attestations", [coldkey, attester], block_hash)
            if attester != coldkey
            else None
        )
        if reverse is not None:
            preview.warnings.append(
                f"no attestation currently exists for attester {attester} on coldkey {coldkey} "
                f"(an attestation exists in the reverse direction; did you mean {reverse_op}?)"
            )
        else:
            preview.warnings.append(
                f"no attestation currently exists for attester {attester} on coldkey {coldkey}"
            )
        return preview
    person_id, _, deposit_rao = parse_stored_attestation(existing)
    deposit = Balance.from_rao(deposit_rao)
    preview.facts.append(("Stored person_id", person_id))
    preview.facts.append(("Deposit refunded", f"{deposit} -> attester {attester}"))
    preview.effects.append(f"release {deposit} hold back to attester {attester}")
    return preview


@register
@dataclass
class AttestPersonhood(Intent):
    """Attest or refresh a coldkey's proof-of-personhood record under the signing attester.

    Writes ``Personhood.Attestations[(attester, coldkey)]`` with a 32-byte
    attester-scoped ``person_id`` and an optional inclusive ``expires_at`` block
    number. On first insert, holds ``Personhood.AttestationDeposit`` (0.001 TAO)
    on the signing attester account; refreshes update ``person_id`` and
    ``expires_at`` without charging an additional deposit. The deposit is
    refunded to the attester when the row is removed via ``revoke_personhood``
    or ``unlink_personhood``.
    """

    op = "attest_personhood"
    signer = "coldkey"
    verify = "attestation"
    wraps = (("Personhood", "attest"),)

    coldkey_ss58: str = field(
        metadata={"help": "Target coldkey receiving the personhood attestation."}
    )
    person_id: str = field(
        metadata={"help": "Non-zero 32-byte attester-scoped human identifier as 0x-prefixed hex."}
    )
    expires_at: Optional[int] = field(
        default=None,
        metadata={
            "help": (
                "Optional inclusive expiry block number (must be strictly greater than "
                "the inclusion block). Omit for no expiry."
            )
        },
    )

    def __post_init__(self):
        self.person_id = _normalize_person_id(self.person_id)
        if self.expires_at is not None and (
            isinstance(self.expires_at, bool)
            or not isinstance(self.expires_at, int)
            or self.expires_at <= 0
            or self.expires_at > (1 << 64) - 1
        ):
            raise BittensorError(
                f"expires_at must be a positive u64 block number, got {self.expires_at!r}"
            )

    async def build(self, substrate, wallet: Any):
        target = _resolve_account(self.coldkey_ss58)
        return await substrate.compose(
            calls.Personhood.attest(
                coldkey=target,
                person_id=bytes.fromhex(self.person_id[2:]),
                expires_at=self.expires_at,
            )
        )

    async def preflight(
        self, substrate, dispatch_origin, fee_payer, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        target = _resolve_account(self.coldkey_ss58)
        block_hash = await substrate.block_hash()
        existing, deposit_const, current_block = await asyncio.gather(
            substrate.query("Personhood", "Attestations", [dispatch_origin, target], block_hash),
            substrate.constant("Personhood", "AttestationDeposit", block_hash),
            substrate.block_number(),
        )
        head = int(current_block or 0)
        if self.expires_at is not None and self.expires_at <= head + 1:
            preview.blocks.append(
                f"expires_at ({self.expires_at}) must be greater than next block ({head + 1})"
            )
        if existing is not None:
            _, _, held_rao = parse_stored_attestation(existing)
            held = Balance.from_rao(held_rao)
            preview.facts.append(("Action", "update existing attestation (no additional deposit)"))
            preview.facts.append(("Existing deposit hold", f"{held} (unchanged)"))
            preview.effects.append(
                f"update existing attestation for {target} (existing {held} hold unchanged)"
            )
            return preview

        deposit = Balance.from_rao(int(deposit_const or 0))
        preview.facts.append(("Action", "create new attestation"))
        preview.facts.append(
            ("Refundable deposit hold", f"{deposit} on attester until revoked or unlinked")
        )
        preview.effects.append(f"hold refundable {deposit} deposit on attester {dispatch_origin}")
        return preview

    def summary(self) -> str:
        expiry = f" until block {self.expires_at}" if self.expires_at is not None else ""
        return f"attest {self.coldkey_ss58} as {self.person_id[:10]}...{expiry}"


@register
@dataclass
class RevokePersonhood(Intent):
    """Revoke a coldkey's personhood attestation created by the signing attester.

    Removes ``Personhood.Attestations[(attester, coldkey)]`` and releases the
    stored deposit hold back to the signing attester. Fails with
    ``AttestationNotFound`` when no row exists for ``(attester, coldkey)``.
    """

    op = "revoke_personhood"
    signer = "coldkey"
    verify = "attestation"
    wraps = (("Personhood", "revoke"),)

    coldkey_ss58: str = field(
        metadata={"help": "Coldkey whose attestation under the signing attester to revoke."}
    )

    async def build(self, substrate, wallet: Any):
        target = _resolve_account(self.coldkey_ss58)
        return await substrate.compose(calls.Personhood.revoke(coldkey=target))

    async def preflight(
        self, substrate, dispatch_origin, fee_payer, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        target = _resolve_account(self.coldkey_ss58)
        return await _remove_preflight(
            preview, substrate, dispatch_origin, target, reverse_op="unlink_personhood"
        )

    def summary(self) -> str:
        return f"revoke personhood attestation for {self.coldkey_ss58}"


@register
@dataclass
class UnlinkPersonhood(Intent):
    """Remove a personhood attestation naming the signing coldkey.

    Called by the attested coldkey itself to delete
    ``Personhood.Attestations[(attester, coldkey)]`` without waiting for the
    attester. Releases the stored deposit hold back to ``attester_ss58``. Fails
    with ``AttestationNotFound`` when no row exists.
    """

    op = "unlink_personhood"
    signer = "coldkey"
    verify = "attestation"
    wraps = (("Personhood", "unlink"),)

    attester_ss58: str = field(
        metadata={"help": "Attester account whose attestation on this coldkey to remove."}
    )

    async def build(self, substrate, wallet: Any):
        attester = _resolve_account(self.attester_ss58)
        return await substrate.compose(calls.Personhood.unlink(attester=attester))

    async def preflight(
        self, substrate, dispatch_origin, fee_payer, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        attester = _resolve_account(self.attester_ss58)
        return await _remove_preflight(
            preview, substrate, attester, dispatch_origin, reverse_op="revoke_personhood"
        )

    def summary(self) -> str:
        return f"unlink personhood attestation from attester {self.attester_ss58}"
