"""Chain error descriptions declared (first) by the `Personhood` pallet."""

from __future__ import annotations

DESCRIPTIONS: dict[str, str] = {
    "InvalidPersonId": (
        "`Personhood.attest` received an all-zero 32-byte `person_id`. Every attested "
        "human must have a non-zero 32-byte identifier scoped to the attester account."
    ),
    "InvalidExpiry": (
        "`Personhood.attest` received an `expires_at` block number less than or equal to "
        "the current block number. Pass `None` for no expiry or a future block number."
    ),
    "AttestationNotFound": (
        "`Personhood.revoke` or `Personhood.unlink` targeted an `(attester, coldkey)` "
        "pair that has no stored attestation in `Personhood.Attestations`."
    ),
}
