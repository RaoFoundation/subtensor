"""Chain error descriptions declared by the `PqKeys` pallet."""

from __future__ import annotations

DESCRIPTIONS: dict[str, str] = {
    "AlreadyBound": "This account already has a post-quantum key bound.",
    "MigrationLimitReached": (
        "The per-block limit on post-quantum migrations was reached; retry in a later block."
    ),
    "InvalidMigrationProof": "The migration proof did not verify for this address, key and chain.",
    "InvalidPublicKey": "The post-quantum public key is malformed or has the wrong length.",
    "InvalidPqSignature": "The post-quantum signature proving key possession is invalid.",
    "EcFrozen": (
        "Classical (sr25519/ed25519/ecdsa) signatures are frozen; migrate to a V1 rotating "
        "wallet via migrate_with_proof."
    ),
    "InvalidEthereumSignature": "The ECDSA signature does not recover the claimed H160.",
    "IncompatibleEvmMapping": "The H160's native account mapping is incompatible with PQ binding.",
    "UnboundH160": "The source H160 has no migrated rotating wallet or PQ key binding.",
    "UnsupportedKeyAlgorithm": "The key commitment uses a reserved or unsupported algorithm.",
    "InvalidKeyCommitment": "The key commitment is invalid for this authorization transition.",
    "CommitmentMismatch": "The revealed public key does not match the stored key commitment.",
    "RepeatedRollingCommitment": (
        "A rolling P-384 transaction must advance to a different next commitment."
    ),
    "RollingSignatureNotPrepared": (
        "The rolling key rotation was not prepared by a valid account signature."
    ),
    "RevealAlreadyBound": (
        "The committed ML-DSA key has already been revealed; use the bound-key signature."
    ),
    "BindingNotAllowed": "The account does not meet the runtime's post-quantum binding policy.",
    "AccountStateRequired": "A proof migration requires existing on-chain account state.",
    "SudoNotPqProtected": (
        "Cannot freeze elliptic-curve signatures while the Sudo key relies on ECC; "
        "bind Sudo to ML-DSA-44, ML-DSA-65, SLH-DSA-SHAKE-128s, or a PQ HashedAccount first."
    ),
    "MigrationNotActive": (
        "Emergency V1 rotating seed-proof migration is unavailable until EC freeze "
        "is enabled by Sudo."
    ),
    "InvalidRotatingDescriptor": (
        "The V1 rotating wallet descriptor has an unsupported version or zero initial commitment."
    ),
    "SudoKeyUnset": "No active Sudo account is configured on chain.",
    "BindingIndexRepairPending": (
        "The H160 reverse index is still being rebuilt; retry native governance recovery "
        "after completion."
    ),
}
