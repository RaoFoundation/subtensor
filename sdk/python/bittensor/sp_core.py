"""Chain-matched key primitives backed by the in-repo ``bittensor_core`` binding."""

from __future__ import annotations

import bittensor_core as _backend

BACKEND = "bittensor_core"

CRYPTO_ED25519 = _backend.CRYPTO_ED25519
CRYPTO_SR25519 = _backend.CRYPTO_SR25519
CRYPTO_ECDSA = _backend.CRYPTO_ECDSA
ECDSA_PUBLIC_KEY_LEN = _backend.ECDSA_PUBLIC_KEY_LEN
ED25519_SIGNATURE_LEN = _backend.ED25519_SIGNATURE_LEN
SR25519_SIGNATURE_LEN = _backend.SR25519_SIGNATURE_LEN
ECDSA_SIGNATURE_LEN = _backend.ECDSA_SIGNATURE_LEN
CRYPTO_HASHED = _backend.CRYPTO_HASHED
try:
    CRYPTO_HASHED_ED25519 = _backend.CRYPTO_HASHED_ED25519
    CRYPTO_MLDSA65 = _backend.CRYPTO_MLDSA65
    CRYPTO_MLDSA65_FIXED = _backend.CRYPTO_MLDSA65_FIXED
    CRYPTO_FALCON512 = _backend.CRYPTO_FALCON512
    CRYPTO_FALCON512_HASHED = _backend.CRYPTO_FALCON512_HASHED
    CRYPTO_FALCON1024 = _backend.CRYPTO_FALCON1024
    CRYPTO_FALCON1024_HASHED = _backend.CRYPTO_FALCON1024_HASHED
except AttributeError as error:
    raise ImportError(
        "This SDK requires the matching bittensor-core build with post-quantum account support; "
        "rebuild or upgrade bittensor-core together with bittensor."
    ) from error
CLASSICAL_HASHED_CRYPTO_TYPES = (CRYPTO_HASHED, CRYPTO_HASHED_ED25519)
MLDSA_CRYPTO_TYPES = (CRYPTO_MLDSA65, CRYPTO_MLDSA65_FIXED)
FALCON512_CRYPTO_TYPES = (CRYPTO_FALCON512, CRYPTO_FALCON512_HASHED)
FALCON1024_CRYPTO_TYPES = (CRYPTO_FALCON1024, CRYPTO_FALCON1024_HASHED)
FALCON_CRYPTO_TYPES = (*FALCON512_CRYPTO_TYPES, *FALCON1024_CRYPTO_TYPES)
PQ_CRYPTO_TYPES = (*MLDSA_CRYPTO_TYPES, *FALCON_CRYPTO_TYPES)
FIXED_PQ_CRYPTO_TYPES = (CRYPTO_MLDSA65_FIXED, CRYPTO_FALCON512, CRYPTO_FALCON1024)
HASHED_CRYPTO_TYPES = (
    *CLASSICAL_HASHED_CRYPTO_TYPES,
    CRYPTO_MLDSA65,
    CRYPTO_FALCON512_HASHED,
    CRYPTO_FALCON1024_HASHED,
)
# Legacy name for the variable-proof wire family; use requires_registration()
# for lifecycle decisions because fixed PQ keys have no authority registry.
REGISTERED_CRYPTO_TYPES = (*CLASSICAL_HASHED_CRYPTO_TYPES, *PQ_CRYPTO_TYPES)
PQ_PROFILES = {
    CRYPTO_MLDSA65: 4,
    CRYPTO_MLDSA65_FIXED: 5,
    CRYPTO_FALCON512_HASHED: 6,
    CRYPTO_FALCON512: 7,
    CRYPTO_FALCON1024_HASHED: 8,
    CRYPTO_FALCON1024: 9,
}


def pq_lengths(crypto_type: int) -> tuple[int, int]:
    """Canonical public-key and signature byte lengths; never infer from input."""
    if crypto_type in MLDSA_CRYPTO_TYPES:
        return 1952, 3309
    if crypto_type in FALCON512_CRYPTO_TYPES:
        return 897, 666
    if crypto_type in FALCON1024_CRYPTO_TYPES:
        return 1793, 1280
    raise ValueError("unsupported post-quantum signing scheme")


def is_stateless_pq_descriptor(descriptor: bytes) -> bool:
    return len(descriptor) == 66 and descriptor[0] == 2 and descriptor[1] in (5, 7, 9)


def is_stateless_pq(keypair) -> bool:
    return getattr(
        keypair, "crypto_type", None
    ) in FIXED_PQ_CRYPTO_TYPES and not _is_pq_migration_keypair(keypair)


def is_stateless_mldsa_descriptor(descriptor: bytes) -> bool:
    """Fixed MS authenticates its key without an authority registry."""
    return len(descriptor) == 66 and descriptor[:2] == b"\x02\x05"


def is_stateless_mldsa(keypair) -> bool:
    return is_stateless_pq(keypair) and keypair.crypto_type == CRYPTO_MLDSA65_FIXED


def _is_pq_migration_keypair(keypair) -> bool:
    """Check ``is_pq_migration`` without invoking custom ``__getattr__`` hooks."""
    cls_attr = getattr(type(keypair), "is_pq_migration", None)
    if cls_attr is not None:
        return bool(
            cls_attr.__get__(keypair, type(keypair)) if hasattr(cls_attr, "__get__") else cls_attr
        )
    try:
        inst_dict = object.__getattribute__(keypair, "__dict__")
    except AttributeError:
        return False
    return bool(inst_dict.get("is_pq_migration", False))


def is_hashed_account_key(keypair) -> bool:
    """Whether ``keypair`` belongs to the hashed/registered-account family.

    PQ migration signers reuse wire signature variants 4 (P-384 rolling) and 6
    (SLH-DSA), which overlap ``CRYPTO_HASHED`` (4) and ``CRYPTO_HASHED_ED25519``
    (6). Exclude ``is_pq_migration`` explicitly so migration signers never enter
    hashed-account code paths.
    """
    return (
        not _is_pq_migration_keypair(keypair)
        and getattr(keypair, "crypto_type", None) in REGISTERED_CRYPTO_TYPES
    )


def requires_registration(keypair) -> bool:
    """Only rotating hashed accounts require authority registration."""
    return (
        not _is_pq_migration_keypair(keypair)
        and getattr(keypair, "crypto_type", None) in HASHED_CRYPTO_TYPES
    )


def account_crypto_type(crypto_type: int, account_type: str | None = None) -> int:
    """Compose account mode and signing scheme; None preserves legacy key codes."""
    for fixed, hashed in (
        (CRYPTO_MLDSA65_FIXED, CRYPTO_MLDSA65),
        (CRYPTO_FALCON512, CRYPTO_FALCON512_HASHED),
        (CRYPTO_FALCON1024, CRYPTO_FALCON1024_HASHED),
    ):
        if crypto_type not in (fixed, hashed):
            continue
        if account_type is None:
            return crypto_type
        if account_type == "hashed":
            return hashed
        if account_type == "standard":
            return fixed
        raise ValueError("account type must be standard or hashed")
    if account_type is None and crypto_type in (0, 1, 4, 6):
        return crypto_type
    modes = {
        "standard": {0: 0, 1: 1, 4: 1, 6: 0},
        "hashed": {0: 6, 1: 4, 4: 4, 6: 6},
    }
    try:
        return modes[account_type][crypto_type]
    except KeyError:
        raise ValueError(
            "account type must be standard or hashed with a supported signing scheme"
        ) from None


Keypair = _backend.Keypair
KeyfileError = _backend.KeyfileError
WrongPasswordError = _backend.WrongPasswordError

# Native bittensor_core names
verify = _backend.verify
ss58_decode = _backend.ss58_decode
ss58_encode = _backend.ss58_encode
ecdsa_account_id = _backend.ecdsa_account_id
ecdsa_ss58_encode = _backend.ecdsa_ss58_encode
decode_hashed_receiving_address = _backend.decode_hashed_receiving_address
decode_mldsa_receiving_address = _backend.decode_mldsa_receiving_address
encode_mldsa_receiving_address = _backend.encode_mldsa_receiving_address
decrypt_keyfile_data = _backend.decrypt_keyfile_data
deserialize_keypair_from_keyfile_data = _backend.deserialize_keypair_from_keyfile_data
encrypt_keyfile_data = _backend.encrypt_keyfile_data
get_password_from_environment = _backend.get_password_from_environment
keyfile_data_encryption_method = _backend.keyfile_data_encryption_method
keyfile_data_is_encrypted = _backend.keyfile_data_is_encrypted
keyfile_data_is_encrypted_ansible = _backend.keyfile_data_is_encrypted_ansible
keyfile_data_is_encrypted_legacy = _backend.keyfile_data_is_encrypted_legacy
keyfile_data_is_encrypted_nacl = _backend.keyfile_data_is_encrypted_nacl
save_password_to_environment = _backend.save_password_to_environment
serialized_keypair_to_keyfile_data = _backend.serialized_keypair_to_keyfile_data

# Native names newer than some installable cores, mapped to the first
# bittensor-core that exports them. A mismatched older core still imports;
# only calling the missing helper fails.
_CORE_HELPERS_SINCE = {
    "verify_strict": "0.1.10",
    "encode_password_for_environment": "0.1.10",
}


def _core_helper(name: str):
    native = getattr(_backend, name, None)
    if native is not None:
        return native
    version = _CORE_HELPERS_SINCE[name]

    def unavailable(*args, **kwargs):
        raise RuntimeError(
            f"bittensor.sp_core.{name} requires bittensor-core>={version}; "
            "rebuild or upgrade bittensor-core together with bittensor."
        )

    unavailable.__name__ = unavailable.__qualname__ = name
    return unavailable


verify_strict = _core_helper("verify_strict")
encode_password_for_environment = _core_helper("encode_password_for_environment")

# Backwards-compatible aliases (pre-migration bittensor.sp_core API)
verify_signature = verify
decode_ss58 = ss58_decode
encode_ss58 = ss58_encode


def sign(message: bytes, *, mnemonic: str, crypto_type: int = CRYPTO_SR25519) -> bytes:
    """Sign raw bytes with a key derived from ``mnemonic``."""
    keypair = _backend.Keypair.create_from_mnemonic(mnemonic, crypto_type)
    return bytes(keypair.sign(message))


def encode_hashed_receiving_address(descriptor: bytes) -> str:
    """Encode a network-independent descriptor and checksum."""
    return _backend.encode_hashed_receiving_address(descriptor)


def verify_hashed_authorization(
    proof: bytes,
    payload: bytes,
    descriptor: bytes,
    generation: int,
    expected_commitment: bytes,
    account: bytes | None = None,
) -> bool:
    """Verify an SR/ED rotating proof against independently trusted authority.

    Pass ``account`` (32-byte permanent ``AccountId32``) when verifying signatures
    produced by an in-place migrated wallet whose permanent account differs from
    ``account_id(descriptor)``.
    """
    if account is None:
        return bool(
            _backend.verify_hashed_authorization(
                proof, payload, descriptor, generation, expected_commitment
            )
        )
    try:
        return bool(
            _backend.verify_hashed_authorization(
                proof, payload, descriptor, generation, expected_commitment, account
            )
        )
    except TypeError as error:
        raise RuntimeError(
            "verifying an in-place migrated hashed authorization with an explicit `account` "
            "requires a newer `bittensor-core` native extension"
        ) from error


def verify_mldsa_authorization(
    proof: bytes, payload: bytes, descriptor: bytes, generation: int, expected_commitment: bytes
) -> bool:
    """Verify a complete transaction proof against an independently trusted record."""
    return bool(
        _backend.verify_mldsa_authorization(
            proof, payload, descriptor, generation, expected_commitment
        )
    )


_CURVE25519_P = (1 << 255) - 19
_CURVE25519_SQRT_M1 = pow(2, (_CURVE25519_P - 1) // 4, _CURVE25519_P)
_CURVE25519_D = (-121665 * pow(121666, _CURVE25519_P - 2, _CURVE25519_P)) % _CURVE25519_P


def _curve25519_sqrt_ratio_i(u: int, v: int) -> tuple[bool, int]:
    p = _CURVE25519_P
    u %= p
    v %= p
    v3 = (v * v * v) % p
    v7 = (v3 * v3 * v) % p
    r = (u * v3 * pow((u * v7) % p, (p - 5) // 8, p)) % p
    check = (v * r * r) % p
    correct = check == u
    flipped = check == (-u) % p
    flipped_i = check == ((-u) * _CURVE25519_SQRT_M1) % p
    if flipped or flipped_i:
        r = (r * _CURVE25519_SQRT_M1) % p
    if r & 1:
        r = (-r) % p
    return (correct or flipped), r


def _decompresses_edwards_y(account: bytes) -> bool:
    p = _CURVE25519_P
    y = (int.from_bytes(account, "little") & ((1 << 255) - 1)) % p
    yy = (y * y) % p
    ok, _r = _curve25519_sqrt_ratio_i((yy - 1) % p, (_CURVE25519_D * yy + 1) % p)
    return ok


def _decompresses_ristretto(account: bytes) -> bool:
    p = _CURVE25519_P
    s = int.from_bytes(account, "little")
    if s >= p or (s & 1) != 0:
        return False
    ss = (s * s) % p
    u1 = (1 - ss) % p
    u2 = (1 + ss) % p
    u2_sqr = (u2 * u2) % p
    v = ((-_CURVE25519_D) * u1 * u1 - u2_sqr) % p
    ok, invsqrt = _curve25519_sqrt_ratio_i(1, (v * u2_sqr) % p)
    if not ok:
        return False
    dx = (invsqrt * u2) % p
    dy = (invsqrt * dx * v) % p
    x = (2 * s * dx) % p
    if x & 1:
        x = (-x) % p
    y = (u1 * dy) % p
    t = (x * y) % p
    return (t & 1) == 0 and y != 0


def rejects_legacy_public_keys(account: bytes) -> bool:
    """Return True iff 32-byte ``account`` is off both Ed25519 (ZIP-215) and Ristretto255."""
    raw = bytes(account)
    if len(raw) != 32:
        raise ValueError("account ID must be exactly 32 bytes")
    native = getattr(_backend, "rejects_legacy_public_keys", None)
    if native is not None:
        return bool(native(raw))
    return (not _decompresses_edwards_y(raw)) and (not _decompresses_ristretto(raw))


def is_off_curve(keypair_or_account) -> bool:
    """Return True iff the keypair or 32-byte/SS58 account is off Ed25519 and Ristretto255."""
    if isinstance(keypair_or_account, (bytes, bytearray, memoryview)):
        raw = bytes(keypair_or_account)
    elif isinstance(keypair_or_account, str):
        raw = bytes(ss58_decode(keypair_or_account))
    else:
        pk = getattr(keypair_or_account, "public_key", None)
        if pk is not None:
            raw = bytes(pk)
        else:
            ss58 = getattr(keypair_or_account, "ss58_address", None)
            if not isinstance(ss58, str):
                return False
            raw = bytes(ss58_decode(ss58))
    return len(raw) == 32 and rejects_legacy_public_keys(raw)
