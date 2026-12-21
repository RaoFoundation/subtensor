"""Deterministic ML-DSA-65, SLH-DSA, and rolling P-384 migration wallets."""

from __future__ import annotations

import contextlib
import hashlib
import json
import os
import re
from pathlib import Path
from typing import Any

import bittensor_core

from . import wallets
from .sp_core import Keypair, decrypt_keyfile_data, keyfile_data_is_encrypted, ss58_decode
from .wallet import Wallet, _wallet_directory_lock

PQ_SCHEMES = ("ml-dsa-65", "slh-dsa-shake-128s", "ml-dsa-44", "p384-rolling")
EC_BIND_SCHEMES = ("ml-dsa-65", "slh-dsa-shake-128s", "ml-dsa-44")
SUDO_PQ_SCHEMES = ("ml-dsa-44", "ml-dsa-65", "slh-dsa-shake-128s")
ROTATING_MIGRATION_SCHEMES = ("hashed-sr25519", "hashed-ed25519")
GOVERNANCE_RECOVERY_SCHEMES = ("ml-dsa-65", "slh-dsa-shake-128s")
_PQ_PUBLIC_KEY_LEN = {"ml-dsa-65": 1952, "slh-dsa-shake-128s": 32, "ml-dsa-44": 1312}
_PQ_RUNTIME_SCHEME = {
    "ml-dsa-65": "MlDsa65",
    "slh-dsa-shake-128s": "SlhDsaShake128s",
    "ml-dsa-44": "MlDsa44",
}
_PQ_SIGNATURE_LEN = {"ml-dsa-65": 3309, "slh-dsa-shake-128s": 7856, "ml-dsa-44": 2420}
_PQ_VERSION = {"ml-dsa-65": 3, "slh-dsa-shake-128s": 6, "ml-dsa-44": 8, "p384-rolling": 4}
DEFAULT_ROLLING_SCAN_LIMIT = 100_000
_ROLLING_SCAN_CHUNK = 4_096
_ROLLING_REORG_WINDOW = 64
_NO_MINI_SECRET = (
    "no base sr25519 mini secret is available (derived, hardware, expanded-key, or other key "
    "type); bind with a PQ key you control or transfer funds to a new PQ-capable wallet"
)
_NO_ED25519_MINI_SECRET = (
    "no base ed25519 mini secret is available (derived, hardware, expanded-key, or other key "
    "type); bind with a PQ key you control or transfer funds to a new PQ-capable wallet"
)


def normalize_scheme(scheme: str) -> str:
    """Convert a runtime SCALE enum variant name to its public metadata name."""
    return {
        "MlDsa44": "ml-dsa-44",
        "mlDsa44": "ml-dsa-44",
        "MlDsa65": "ml-dsa-65",
        "mlDsa65": "ml-dsa-65",
        "SlhDsaShake128s": "slh-dsa-shake-128s",
        "slhDsaShake128s": "slh-dsa-shake-128s",
        "P384Rolling": "p384-rolling",
        "p384Rolling": "p384-rolling",
    }.get(scheme, scheme)


def normalize_rotating_scheme(scheme: str) -> str:
    """Normalize a V1 rotating scheme name to ``hashed-sr25519`` or ``hashed-ed25519``."""
    normalized = {
        "hashed-sr25519": "hashed-sr25519",
        "sr25519": "hashed-sr25519",
        "Sr25519": "hashed-sr25519",
        "hashed-ed25519": "hashed-ed25519",
        "ed25519": "hashed-ed25519",
        "Ed25519": "hashed-ed25519",
    }.get(scheme.strip() if isinstance(scheme, str) else "")
    if normalized is None:
        raise ValueError(
            f"unsupported V1 rotating migration scheme: {scheme!r} "
            "(expected hashed-sr25519 or hashed-ed25519)"
        )
    return normalized


def rotating_crypto_type(scheme: str) -> int:
    normalized = normalize_rotating_scheme(scheme)
    return (
        wallets.CRYPTO_HASHED if normalized == "hashed-sr25519" else wallets.CRYPTO_HASHED_ED25519
    )


def rotating_key_alg(scheme: str) -> int:
    normalized = normalize_rotating_scheme(scheme)
    return 3 if normalized == "hashed-sr25519" else 4


def validate_rotating_descriptor(
    descriptor: bytes | str | dict[str, Any],
) -> tuple[str, dict[str, Any], bytes]:
    """Validate a V1 ``subtensor_hashed::Descriptor`` from raw/hex bytes or a decoded dict.

    Returns ``(cli_scheme, scale_dict, raw_34_bytes)``.
    """
    if isinstance(descriptor, dict):
        version = int(descriptor.get("version", -1))
        raw_scheme = descriptor.get("scheme")
        if isinstance(raw_scheme, dict):
            raw_scheme = next(iter(raw_scheme), None)
        if version != 1 or not isinstance(raw_scheme, str):
            raise ValueError("V1 rotating descriptor requires version=1 and Sr25519/Ed25519 scheme")
        cli_scheme = normalize_rotating_scheme(raw_scheme)
        scheme_byte = 1 if cli_scheme == "hashed-sr25519" else 3
        scheme_name = "Sr25519" if scheme_byte == 1 else "Ed25519"
        commit = public_bytes(descriptor.get("initial_commitment", b""))
        if len(commit) != 32 or commit == bytes(32):
            raise ValueError("V1 rotating descriptor initial_commitment must be 32 non-zero bytes")
        raw = bytes([1, scheme_byte]) + commit
        return cli_scheme, {"version": 1, "scheme": scheme_name, "initial_commitment": commit}, raw
    try:
        raw = public_bytes(descriptor)
    except (ValueError, TypeError) as error:
        raise ValueError(f"invalid V1 rotating descriptor encoding: {error}") from error
    if len(raw) != 34:
        raise ValueError(f"V1 rotating descriptor must be exactly 34 bytes (got {len(raw)})")
    if raw[0] != 1 or raw[1] not in (1, 3):
        raise ValueError("V1 rotating descriptor must use version 1 and Sr25519 (1) or Ed25519 (3)")
    commit = raw[2:]
    if commit == bytes(32):
        raise ValueError("V1 rotating descriptor initial_commitment must not be all zeros")
    cli_scheme = "hashed-sr25519" if raw[1] == 1 else "hashed-ed25519"
    scheme_name = "Sr25519" if raw[1] == 1 else "Ed25519"
    return cli_scheme, {"version": 1, "scheme": scheme_name, "initial_commitment": commit}, raw


def rotating_descriptor_dict(descriptor: bytes | str | dict[str, Any]) -> dict[str, Any]:
    return validate_rotating_descriptor(descriptor)[1]


def encode_rotating_descriptor(descriptor: bytes | str | dict[str, Any]) -> bytes:
    return validate_rotating_descriptor(descriptor)[2]


def keypair_class(scheme: str):
    if scheme in ("ml-dsa-65", "p384-rolling"):
        return bittensor_core.PqMigrationKeypair
    if scheme == "slh-dsa-shake-128s":
        return bittensor_core.SlhPqMigrationKeypair
    if scheme == "ml-dsa-44":
        return bittensor_core.MlDsa44PqMigrationKeypair
    raise ValueError(f"unsupported PQ migration scheme: {scheme}")


def _role_files(wallet: Any, role: str = "coldkey") -> tuple[Any, Any]:
    if role == "coldkey":
        return wallet.coldkey_file, wallet.coldkeypub_file
    if role == "hotkey":
        return wallet.hotkey_file, wallet.hotkeypub_file
    raise ValueError(f"role must be 'coldkey' or 'hotkey', got {role!r}")


def _role_pub(wallet: Any, role: str = "coldkey") -> Any:
    if role == "coldkey":
        return wallet.coldkeypub
    if role == "hotkey":
        try:
            return wallet.hotkeypub
        except (AttributeError, FileNotFoundError):
            return wallet.hotkey
    raise ValueError(f"role must be 'coldkey' or 'hotkey', got {role!r}")


def wallet_public_metadata(wallet: Wallet, role: str = "coldkey") -> dict[str, Any] | None:
    try:
        _, pub_file = _role_files(wallet, role)
        data = json.loads(Path(pub_file.path).read_text())
        return data if isinstance(data, dict) else None
    except (AttributeError, OSError, ValueError, TypeError):
        return None


def wallet_scheme(wallet: Wallet, role: str = "coldkey") -> str | None:
    data = (
        wallet_public_metadata(wallet)
        if role == "coldkey"
        else wallet_public_metadata(wallet, role)
    )
    value = data.get("pqKeyType") if data else None
    return value if isinstance(value, str) else None


def wallet_pq_public_key(wallet: Wallet, role: str = "coldkey") -> bytes | None:
    data = (
        wallet_public_metadata(wallet)
        if role == "coldkey"
        else wallet_public_metadata(wallet, role)
    )
    raw = data.get("pqPublicKey") if data else None
    if raw is None:
        return None
    try:
        return public_bytes(raw)
    except (ValueError, TypeError):
        return None


def wallet_initial_commitment(wallet: Wallet, role: str = "coldkey") -> bytes | None:
    data = (
        wallet_public_metadata(wallet)
        if role == "coldkey"
        else wallet_public_metadata(wallet, role)
    )
    raw = data.get("pqInitialCommitment") if data else None
    if raw is None:
        return None
    try:
        digest = public_bytes(raw)
        return digest if len(digest) == 32 else None
    except (ValueError, TypeError):
        return None


def load_wallet_key(wallet: Wallet, password: str, role: str = "coldkey"):
    """Decrypt the PQ keypair stored in a PQ wallet, checked against its linked address."""
    scheme = wallet_scheme(wallet, role)
    if scheme not in PQ_SCHEMES or scheme == "p384-rolling":
        raise ValueError("wallet has no direct PQ key")
    secret_file, _ = _role_files(wallet, role)
    address = ss58_decode(_role_pub(wallet, role).ss58_address)
    return keypair_class(scheme).load(secret_file.path, password, address)[0]


def fingerprint(public_key: bytes) -> str:
    return hashlib.blake2b(public_key, digest_size=32).hexdigest()[:16]


def public_bytes(value: Any) -> bytes:
    return bytes.fromhex(value.removeprefix("0x")) if isinstance(value, str) else bytes(value)


def commitment(public_key: bytes, algorithm: str = "MlDsa65") -> str:
    alg = {"P384Rolling": 0, "MlDsa65": 1}[algorithm]
    return hashlib.blake2b(
        b"bittensor/pq-keys/commitment/v1" + bytes([alg]) + public_key,
        digest_size=32,
    ).hexdigest()


def is_pq_wallet(wallet: Wallet, role: str = "coldkey") -> bool:
    """Detect a linked PQ wallet from its public, unauthenticated metadata."""
    if role not in ("coldkey", "hotkey"):
        return False
    scheme = wallet_scheme(wallet) if role == "coldkey" else wallet_scheme(wallet, role)
    return scheme in PQ_SCHEMES


def check_distinct_wallet_paths(source: Any, destination: Any, *, role: str = "coldkey") -> None:
    """Refuse aliasing between source and destination keyfile paths."""
    attrs = (
        ("hotkey_file", "hotkeypub_file")
        if role == "hotkey"
        else ("coldkey_file", "coldkeypub_file")
    )
    source_paths: set[Path] = set()
    dest_paths: set[Path] = set()
    for attr in attrs:
        src_file = getattr(source, attr, None)
        dst_file = getattr(destination, attr, None)
        src_path = getattr(src_file, "path", None)
        dst_path = getattr(dst_file, "path", None)
        if isinstance(src_path, (str, Path)):
            source_paths.add(Path(src_path).resolve())
        if isinstance(dst_path, (str, Path)):
            dest_paths.add(Path(dst_path).resolve())
    if source_paths & dest_paths:
        raise ValueError(
            f"destination --pq-wallet-name must be distinct from the source wallet "
            f"so the source {role} is never overwritten"
        )


def _read_stdin_secret() -> bytes:
    import sys

    encoded = sys.stdin.readline().strip()
    if not re.fullmatch(r"(?:0x)?[0-9a-fA-F]{64}", encoded):
        raise ValueError("--seed-stdin requires exactly 32 hex bytes")
    return bytes.fromhex(encoded.removeprefix("0x"))


def mini_secret(
    wallet: Wallet,
    coldkey: Any,
    *,
    seed_stdin: bool = False,
    role: str = "coldkey",
    password: str | None = None,
) -> bytes:
    """Recover and authenticate a base sr25519 or ed25519 mini secret."""
    if coldkey.crypto_type not in (wallets.CRYPTO_SR25519, wallets.CRYPTO_ED25519):
        raise ValueError(_NO_MINI_SECRET)
    no_secret_message = (
        _NO_ED25519_MINI_SECRET
        if coldkey.crypto_type == wallets.CRYPTO_ED25519
        else _NO_MINI_SECRET
    )
    scheme_name = "ed25519" if coldkey.crypto_type == wallets.CRYPTO_ED25519 else "sr25519"
    mini = _read_stdin_secret() if seed_stdin else None
    if mini is None:
        secret_file, _ = _role_files(wallet, role)
        raw = Path(secret_file.path).read_bytes()
        if keyfile_data_is_encrypted(raw):
            password = wallets.resolve_wallet_password(wallet, password=password, role=role)
            if password is None:
                from .keyfiles import resolve_key_password

                password = resolve_key_password(prompt=f"Enter {role} password: ")
            raw = decrypt_keyfile_data(raw, password)
        data = json.loads(raw)
        encoded = data.get("secretSeed")
        if isinstance(encoded, str):
            try:
                candidate = bytes.fromhex(encoded.removeprefix("0x"))
            except ValueError:
                candidate = b""
            if len(candidate) == 32:
                mini = candidate
        if mini is None and data.get("secretPhrase"):
            try:
                mini = bytes(bittensor_core.mini_secret_from_mnemonic(data["secretPhrase"]))
            except ValueError as error:
                raise ValueError(no_secret_message) from error
    if (
        mini is None
        or Keypair.create_from_seed(mini, coldkey.crypto_type).ss58_address != coldkey.ss58_address
    ):
        raise ValueError(
            no_secret_message
            if mini is None
            else f"mini secret does not reproduce this wallet's {scheme_name} address"
        )
    return mini


def substrate_base_migration_key(
    mini: bytes, scheme: str, expected_slh_public: bytes | None = None
):
    """Restore a bound base SLH key or derive a new key from its canonical mini-secret."""
    key = keypair_class(scheme).from_mini_secret(mini)
    if expected_slh_public is None or bytes(key.public_key) == expected_slh_public:
        return key
    if scheme == "slh-dsa-shake-128s":
        # Earlier versions used the ML-DSA-derived seed for passphrases without junctions.
        previous_seed = hashlib.blake2b(mini + b"bittensor/ml-dsa-65", digest_size=32).digest()
        previous = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(previous_seed)
        if bytes(previous.public_key) == expected_slh_public:
            return previous
    raise ValueError("neither SLH derivation matches the requested recovery public key")


def _configured_rolling_scan_limit(max_scan: int | None) -> int:
    if max_scan is not None:
        return int(max_scan)
    raw = os.environ.get("BT_PQ_ROLLING_SCAN_LIMIT")
    if raw:
        try:
            parsed = int(raw)
        except ValueError as error:
            raise ValueError("BT_PQ_ROLLING_SCAN_LIMIT must be a positive integer") from error
        if parsed < 1:
            raise ValueError("BT_PQ_ROLLING_SCAN_LIMIT must be a positive integer")
        return parsed
    return DEFAULT_ROLLING_SCAN_LIMIT


def recover_rolling_keypair(
    source: Any,
    expected_commitment: bytes | str,
    *,
    start_hint: int = 0,
    max_scan: int | None = None,
):
    """Locate the active P-384 rolling keypair for ``expected_commitment``.

    Probes the hinted and immediately preceding indices first, then advances and
    checks recent indices below ``start_hint`` and finally ``0..start_hint`` to
    recover cleanly across a chain reorg. When ``source`` is a Rust
    ``PqMigrationSigner`` or ``PqMigrationKeypair``, scanning stays inside Rust
    so raw rolling seed bytes are never exposed in Python memory.
    """
    expected = public_bytes(expected_commitment)
    if len(expected) != 32:
        raise ValueError("rolling P-384 commitment must be 32 bytes")
    limit = _configured_rolling_scan_limit(max_scan)
    if limit < 1:
        raise ValueError("max_scan must be at least 1")
    hint = max(0, int(start_hint))

    def _probe(start: int, steps: int):
        if steps <= 0:
            return None
        if hasattr(source, "recover_p384_rolling"):
            return source.recover_p384_rolling(expected, start, steps)
        return bittensor_core.P384RollingKeypair.recover_from(bytes(source), expected, start, steps)

    if hint > 0xFFFF_FFFF:
        raise ValueError("rolling start_hint exceeds the u32 index range")
    found = _probe(hint, 1)
    if found is not None:
        return found
    if hint:
        found = _probe(hint - 1, 1)
        if found is not None:
            return found

    remaining = limit - 1
    cursor = hint + 1
    # 1. Probe a small forward window first, then the recent reorg window right
    # below hint before scanning up to 100k forward indices on a >1-tx reorg.
    near_forward = min(remaining, _ROLLING_REORG_WINDOW, 0xFFFF_FFFF - cursor + 1)
    if near_forward > 0:
        found = _probe(cursor, near_forward)
        if found is not None:
            return found
        cursor += near_forward
        remaining -= near_forward

    recent_start = max(0, hint - _ROLLING_REORG_WINDOW) if hint > 0 else 0
    if hint > 1 and recent_start < hint - 1:
        found = _probe(recent_start, hint - 1 - recent_start)
        if found is not None:
            return found

    while remaining > 0 and cursor <= 0xFFFF_FFFF:
        chunk = min(remaining, _ROLLING_SCAN_CHUNK, 0xFFFF_FFFF - cursor + 1)
        found = _probe(cursor, chunk)
        if found is not None:
            return found
        cursor += chunk
        remaining -= chunk

    # 2. Deep reorg fallback: probe [0, recent_start).
    if recent_start > 0:
        cursor = 0
        fallback_end = min(recent_start, limit)
        while cursor < fallback_end:
            chunk = min(fallback_end - cursor, _ROLLING_SCAN_CHUNK)
            found = _probe(cursor, chunk)
            if found is not None:
                return found
            cursor += chunk

    raise ValueError(
        f"could not recover P-384 rolling keypair within {limit} indices "
        f"(starting from index {hint})"
    )


def unlock_pq_signer(wallet: Wallet, role: str = "coldkey", **unlock_options):
    password = wallets.resolve_wallet_password(wallet, role=role, **unlock_options)
    if password is None:
        from .keyfiles import resolve_key_password

        label = "PQ hotkey" if role == "hotkey" else "PQ wallet"
        password = resolve_key_password(prompt=f"Enter {label} password: ")
    if password is None:
        raise ValueError("password required to decrypt PQ wallet")
    scheme = wallet_scheme(wallet) if role == "coldkey" else wallet_scheme(wallet, role)
    if scheme not in PQ_SCHEMES:
        raise ValueError("wallet has no supported PQ migration link")
    if scheme == "slh-dsa-shake-128s":
        signer_class = bittensor_core.SlhPqMigrationSigner
    elif scheme == "ml-dsa-44":
        signer_class = bittensor_core.MlDsa44PqMigrationSigner
    else:
        signer_class = bittensor_core.PqMigrationSigner
    secret_file, _ = _role_files(wallet, role)
    pub = _role_pub(wallet, role)
    return signer_class.from_keyfile(secret_file.path, password, ss58_decode(pub.ss58_address))


class PqMigrationSigner:
    """SDK signer for the original account and its bound PQ key."""

    is_pq_migration = True
    is_p384_rolling = False

    def __init__(self, wallet: Wallet, role: str = "coldkey", **unlock_options):
        if role not in ("coldkey", "hotkey"):
            raise ValueError(f"role must be 'coldkey' or 'hotkey', got {role!r}")
        self.role = role
        self.scheme = wallet_scheme(wallet) if role == "coldkey" else wallet_scheme(wallet, role)
        if self.scheme not in PQ_SCHEMES:
            raise ValueError("wallet has no supported PQ migration link")
        self.crypto_type = _PQ_VERSION[self.scheme]
        self.is_p384_rolling = self.scheme == "p384-rolling"
        self._supports_p384_rolling = self.is_p384_rolling
        self.ss58_address = _role_pub(wallet, role).ss58_address
        self._unlock_options = unlock_options
        self._wallet = wallet
        self._signer = None
        self.cached_index = 0

    def _unlock(self):
        if self._signer is None:
            options = dict(self._unlock_options)
            if options.get("password") is None:
                from .keyfiles import resolve_key_password

                password = wallets.resolve_wallet_password(self._wallet, role=self.role, **options)
                if password is None:
                    label = "PQ hotkey" if self.role == "hotkey" else "PQ wallet"
                    password = resolve_key_password(prompt=f"Enter {label} password: ")
                if password is None:
                    raise ValueError("password required to decrypt PQ wallet")
                options = {"password": password}
            if self.role == "coldkey":
                self._signer = unlock_pq_signer(self._wallet, **options)
            else:
                self._signer = unlock_pq_signer(self._wallet, role=self.role, **options)
        return self._signer

    @property
    def public_key(self) -> bytes:
        return bytes(ss58_decode(self.ss58_address))

    @property
    def pq_public_key(self) -> bytes:
        if self.is_p384_rolling:
            signer = self._unlock()
            if hasattr(signer, "p384_rolling_keypair"):
                return bytes(signer.p384_rolling_keypair(0).public_key)
            initial = (
                wallet_initial_commitment(self._wallet)
                if self.role == "coldkey"
                else wallet_initial_commitment(self._wallet, self.role)
            )
            if initial is not None:
                recovered = signer.recover_p384_rolling(initial, 0, 1)
                if recovered is not None:
                    return bytes(recovered.public_key)
            return bytes(signer.sign_p384_rolling(0, b""))[:49]
        return bytes(self._unlock().public_key)

    def sign(self, payload: bytes) -> bytes:
        # Full account-linked fields where required; the codec supplies the variant.
        if self.is_p384_rolling:
            index = self.cached_index
            signed = bytes(self._unlock().sign_p384_rolling(index, payload))
            self.cached_index = index + 1
            return signed
        if getattr(self, "is_pq_commitment_reveal", False):
            return bytes(self._unlock().sign_reveal(payload))
        return bytes(self._unlock().sign(payload))

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        """Sign the full payload; never apply the legacy 256-byte hash shortening."""
        return self.sign(_migration_signing_payload(self.public_key, unsigned))

    def transition_signer(
        self,
        *,
        next_alg: int,
        next_hash: bytes,
    ) -> "P384TransitionSigner":
        """Build a variant-7 signer transitioning to ``(next_alg, next_hash)``."""
        if not (self.is_p384_rolling or getattr(self, "_supports_p384_rolling", False)):
            raise ValueError("rolling transition requires a p384-rolling wallet")
        return P384TransitionSigner(self, next_alg=next_alg, next_hash=bytes(next_hash))

    def transition_to_mldsa65(
        self,
        *,
        target_public_key: bytes | None = None,
    ) -> "P384TransitionSigner":
        """Build a variant-7 signer transitioning this rolling account to an ML-DSA-65 commitment.

        Defaults to the deterministic ML-DSA-65 key derived from the same PQ wallet seed.
        """
        if not (self.is_p384_rolling or getattr(self, "_supports_p384_rolling", False)):
            raise ValueError("rolling transition requires a p384-rolling wallet")
        public = (
            bytes(target_public_key)
            if target_public_key is not None
            else bytes(self._unlock().public_key)
        )
        if len(public) != 1952:
            raise ValueError("ML-DSA-65 target public key must be 1,952 bytes")
        next_hash = bytes.fromhex(commitment(public, "MlDsa65"))
        return self.transition_signer(next_alg=1, next_hash=next_hash)


class P384TransitionSigner:
    """Variant-7 signer transitioning a P-384 rolling commitment to ``(next_alg, next_hash)``."""

    is_pq_migration = True
    is_p384_rolling = True
    is_p384_transition = True

    def __init__(self, base: PqMigrationSigner, *, next_alg: int, next_hash: bytes):
        if next_alg not in (0, 1):
            raise ValueError("next_alg must be 0 (P384Rolling) or 1 (MlDsa65)")
        if len(next_hash) != 32:
            raise ValueError("next_hash must be 32 bytes")
        self._base = base
        self.scheme = "p384-rolling"
        self.ss58_address = base.ss58_address
        self.crypto_type = 7
        self.next_alg = next_alg
        self.next_hash = bytes(next_hash)
        self.cached_index = base.cached_index

    def _unlock(self):
        return self._base._unlock()

    @property
    def public_key(self) -> bytes:
        return self._base.public_key

    @property
    def pq_public_key(self) -> bytes:
        return self._base.pq_public_key

    def sign(self, payload: bytes) -> bytes:
        index = self.cached_index
        signer = self._unlock()
        if hasattr(signer, "sign_p384_transition"):
            signed = bytes(
                signer.sign_p384_transition(index, payload, self.next_alg, self.next_hash)
            )
        else:
            signed = bytes(
                signer.p384_rolling_keypair(index).sign_transition(
                    payload, self.next_alg, self.next_hash
                )
            )
        self.cached_index = index + 1
        self._base.cached_index = self.cached_index
        return signed

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        return self.sign(_migration_signing_payload(self.public_key, unsigned))


class _ScopedMldsaRevealSigner:
    """Non-mutating view of a PqMigrationSigner pinned to reveal (v5) or standard (v3)."""

    is_pq_migration = True
    is_p384_rolling = False
    _skip_verify_binding = True

    def __init__(self, signer: PqMigrationSigner, *, reveal: bool):
        self._base = signer
        self.scheme = getattr(signer, "scheme", "ml-dsa-65")
        self.ss58_address = signer.ss58_address
        self.is_pq_commitment_reveal = reveal
        self.crypto_type = 5 if reveal else 3

    @property
    def public_key(self) -> bytes:
        return self._base.public_key

    @property
    def pq_public_key(self) -> bytes:
        return self._base.pq_public_key

    def sign(self, payload: bytes) -> bytes:
        if self.is_pq_commitment_reveal:
            return bytes(self._base._unlock().sign_reveal(payload))
        return bytes(self._base._unlock().sign(payload))

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        return self.sign(_migration_signing_payload(self.public_key, unsigned))


class _ScopedP384RollingSigner:
    """Non-mutating view of a PqMigrationSigner pinned to a specific rolling index (v4)."""

    is_pq_migration = True
    is_p384_rolling = True
    _skip_verify_binding = True

    def __init__(self, signer: PqMigrationSigner, *, index: int):
        self._base = signer
        self._index = int(index)
        self.scheme = "p384-rolling"
        self.ss58_address = signer.ss58_address
        self.crypto_type = 4

    @property
    def public_key(self) -> bytes:
        return self._base.public_key

    @property
    def pq_public_key(self) -> bytes:
        return self._base.pq_public_key

    def sign(self, payload: bytes) -> bytes:
        signed = bytes(self._base._unlock().sign_p384_rolling(self._index, payload))
        self._base.cached_index = max(self._base.cached_index, self._index + 1)
        return signed

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        return self.sign(_migration_signing_payload(self.public_key, unsigned))


class _ScopedP384TransitionSigner:
    """Non-mutating view of a P384TransitionSigner pinned to a specific rolling index (v7)."""

    is_pq_migration = True
    is_p384_rolling = True
    is_p384_transition = True
    _skip_verify_binding = True

    def __init__(self, signer: P384TransitionSigner, *, index: int):
        self._transition = signer
        self._base = signer._base
        self._index = int(index)
        self.scheme = signer.scheme
        self.ss58_address = signer.ss58_address
        self.crypto_type = 7
        self.next_alg = signer.next_alg
        self.next_hash = signer.next_hash

    @property
    def public_key(self) -> bytes:
        return self._transition.public_key

    @property
    def pq_public_key(self) -> bytes:
        return self._transition.pq_public_key

    def sign(self, payload: bytes) -> bytes:
        unlocked = self._transition._unlock()
        if hasattr(unlocked, "sign_p384_transition"):
            signed = bytes(
                unlocked.sign_p384_transition(self._index, payload, self.next_alg, self.next_hash)
            )
        else:
            signed = bytes(
                unlocked.p384_rolling_keypair(self._index).sign_transition(
                    payload, self.next_alg, self.next_hash
                )
            )
        next_index = self._index + 1
        self._transition.cached_index = max(self._transition.cached_index, next_index)
        self._base.cached_index = max(self._base.cached_index, next_index)
        return signed

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        return self.sign(_migration_signing_payload(self.public_key, unsigned))


async def prepare_shielded_pq_signers(substrate, signer) -> tuple[Any, Any]:
    """Return ``(inner_signer, outer_signer)`` for a PQ migration MEV Shield pair.

    - Active ``p384-rolling`` accounts recover their on-chain rolling index ``i`` once
      and return non-mutating scoped signers: ``outer`` at index ``i`` (v4, advancing
      on-chain commitment ``H_i -> H_{i+1}``) and ``inner`` at index ``i + 1`` (v4 or
      v7 transition, verifying against ``H_{i+1}`` after the outer carrier executes).
    - Unrevealed ``ml-dsa-65`` commitment accounts verify the on-chain commitment once
      and return non-mutating scoped signers: ``outer`` as v5 reveal (nonce) and
      ``inner`` as post-reveal standard v3 (nonce + 1).
    - Already-revealed ``ml-dsa-65`` and ``slh-dsa-shake-128s`` return ``(signer, signer)``.
    """
    is_transition = getattr(signer, "is_p384_transition", False) or (
        getattr(signer, "is_pq_migration", False) and getattr(signer, "crypto_type", None) == 7
    )
    if getattr(signer, "scheme", None) in ("slh-dsa-shake-128s", "ml-dsa-44") or (
        getattr(signer, "is_pq_migration", False) and getattr(signer, "crypto_type", None) in (6, 8)
    ):
        return signer, signer
    is_rolling = (
        is_transition
        or getattr(signer, "is_p384_rolling", False)
        or getattr(signer, "_supports_p384_rolling", False)
        or (getattr(signer, "is_pq_migration", False) and getattr(signer, "crypto_type", None) == 4)
    )
    stored = await substrate.query("PqKeys", "PqCommitmentOf", [signer.ss58_address])
    if isinstance(stored, dict):
        algorithm = stored.get("alg")
        if isinstance(algorithm, dict):
            algorithm = next(iter(algorithm), None)
        if algorithm in ("P384Rolling", "p384Rolling"):
            if not is_rolling:
                raise ValueError("on-chain commitment is P384Rolling, not MlDsa65")
            expected = public_bytes(stored["hash"])
            rolling_key = recover_rolling_keypair(
                signer._unlock(), expected, start_hint=getattr(signer, "cached_index", 0)
            )
            index = int(rolling_key.index)
            signer.cached_index = index
            if not is_transition:
                # Reorged back from an unfinalized P-384 -> ML-DSA transition (#52):
                # restore rolling signer state cleanly.
                signer.scheme = "p384-rolling"
                signer.is_p384_rolling = True
                signer.is_pq_commitment_reveal = False
                signer.crypto_type = 4
            if is_transition:
                base = getattr(signer, "_base", signer)
                return _ScopedP384TransitionSigner(
                    signer, index=index + 1
                ), _ScopedP384RollingSigner(base, index=index)
            return _ScopedP384RollingSigner(signer, index=index + 1), _ScopedP384RollingSigner(
                signer, index=index
            )
        if is_transition:
            raise ValueError(f"on-chain commitment is {algorithm}, not P384Rolling")
        if algorithm not in ("MlDsa65", "mlDsa65"):
            raise ValueError(f"on-chain commitment uses unsupported algorithm {algorithm}")
        expected = public_bytes(stored["hash"])
        mldsa_public = bytes(signer._unlock().public_key) if is_rolling else signer.pq_public_key
        if commitment(mldsa_public, "MlDsa65") != expected.hex():
            raise ValueError("local PQ key does not match the on-chain ML-DSA commitment")
        if is_rolling:
            signer.scheme = "ml-dsa-65"
            signer.is_p384_rolling = False
        return _ScopedMldsaRevealSigner(signer, reveal=False), _ScopedMldsaRevealSigner(
            signer, reveal=True
        )
    if is_transition:
        raise ValueError("this address has no on-chain P-384 rolling commitment")
    if is_rolling:
        bound = await substrate.query("PqKeys", "PqKeyOf", [signer.ss58_address])
        if isinstance(bound, dict) and bound.get("public") is not None:
            scheme = bound.get("scheme")
            if isinstance(scheme, dict):
                scheme = next(iter(scheme), None)
            if scheme in ("MlDsa65", "mlDsa65"):
                mldsa_public = bytes(signer._unlock().public_key)
                if public_bytes(bound["public"]) != mldsa_public:
                    raise ValueError("local PQ key does not match the on-chain binding")
                signer.scheme = "ml-dsa-65"
                signer.is_p384_rolling = False
                signer.is_pq_commitment_reveal = False
                signer.crypto_type = 3
                return signer, signer
        raise ValueError("this address has no on-chain P-384 rolling commitment")
    return signer, signer


async def verify_binding(substrate, signer) -> None:
    stored_commitment = await substrate.query("PqKeys", "PqCommitmentOf", [signer.ss58_address])
    is_transition = getattr(signer, "is_p384_transition", False)
    supports_rolling = signer.is_p384_rolling or getattr(signer, "_supports_p384_rolling", False)
    if isinstance(stored_commitment, dict):
        if signer.scheme in ("slh-dsa-shake-128s", "ml-dsa-44"):
            raise ValueError(f"{signer.scheme} requires a direct account binding, not a commitment")
        algorithm = stored_commitment.get("alg")
        algorithm = algorithm if isinstance(algorithm, str) else next(iter(algorithm), None)
        if supports_rolling:
            if algorithm in ("P384Rolling", "p384Rolling"):
                expected = public_bytes(stored_commitment["hash"])
                rolling_key = recover_rolling_keypair(
                    signer._unlock(), expected, start_hint=signer.cached_index
                )
                signer.cached_index = rolling_key.index
                if not is_transition:
                    # Restore rolling state if an earlier unfinalized P-384 -> ML-DSA
                    # transition reorged back to P384Rolling (#52).
                    signer.scheme = "p384-rolling"
                    signer.is_p384_rolling = True
                    signer.is_pq_commitment_reveal = False
                    signer.crypto_type = 4
                return
            if not is_transition and algorithm in ("MlDsa65", "mlDsa65"):
                # Same-seed rolling wallet transitioned on-chain to ML-DSA-65 (#52):
                # adopt ML-DSA-65 reveal mode automatically without manual metadata repair.
                expected = public_bytes(stored_commitment["hash"])
                mldsa_public = bytes(signer._unlock().public_key)
                if commitment(mldsa_public, "MlDsa65") != expected.hex():
                    raise ValueError(
                        "on-chain commitment is MlDsa65, not P384Rolling, and does not match "
                        "this wallet's ML-DSA-65 key"
                    )
                signer.scheme = "ml-dsa-65"
                signer.is_p384_rolling = False
                signer.is_pq_commitment_reveal = True
                signer.crypto_type = 5
                return
            raise ValueError(f"on-chain commitment is {algorithm}, not P384Rolling")
        if algorithm not in ("MlDsa65", "mlDsa65"):
            raise ValueError(f"on-chain commitment uses unsupported algorithm {algorithm}")
        expected = public_bytes(stored_commitment["hash"])
        if commitment(signer.pq_public_key, "MlDsa65") != expected.hex():
            raise ValueError("local PQ key does not match the on-chain ML-DSA commitment")
        signer.is_pq_commitment_reveal = True
        signer.crypto_type = 5
        return
    bound = await substrate.query("PqKeys", "PqKeyOf", [signer.ss58_address])
    if not isinstance(bound, dict) or bound.get("public") is None:
        raise ValueError("this address has no on-chain PQ key binding")
    if supports_rolling and not is_transition:
        scheme = bound.get("scheme")
        if isinstance(scheme, dict):
            scheme = next(iter(scheme), None)
        if scheme in ("MlDsa65", "mlDsa65"):
            mldsa_public = bytes(signer._unlock().public_key)
            if public_bytes(bound["public"]) != mldsa_public:
                raise ValueError("local PQ key does not match the on-chain binding")
            signer.scheme = "ml-dsa-65"
            signer.is_p384_rolling = False
            signer.is_pq_commitment_reveal = False
            signer.crypto_type = 3
            return
    if public_bytes(bound["public"]) != signer.pq_public_key:
        raise ValueError("local PQ key does not match the on-chain binding")
    signer.is_pq_commitment_reveal = False
    signer.crypto_type = _PQ_VERSION[signer.scheme]


def _restore_wallet_file(path: Path, contents: bytes | None, *, is_secret: bool = False) -> None:
    """Best-effort rollback of a wallet file, even if durability fsync keeps failing."""
    from .keyfiles import Keyfile

    if contents is None:
        path.unlink(missing_ok=True)
        return
    try:
        Keyfile(str(path))._write_data(contents, overwrite=True)
    except Exception:
        mode = 0o600 if is_secret else 0o644
        flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC
        fd = os.open(str(path), flags, mode)
        try:
            os.write(fd, contents)
        finally:
            os.close(fd)
        if is_secret:
            os.chmod(path, 0o600)
    else:
        if is_secret:
            os.chmod(path, 0o600)


def _rollback_modified_files(
    modified: set[Path], previous: dict[Path, bytes | None], secret_path: Path
) -> None:
    """Restore every modified path independently without masking the original error."""
    for path in modified:
        with contextlib.suppress(Exception):
            _restore_wallet_file(path, previous[path], is_secret=(path == secret_path))


def save_wallet(
    key,
    source: Wallet,
    destination: Wallet,
    password: str,
    *,
    pq_key_type: str = "ml-dsa-65",
    overwrite: bool = False,
    extra_public_metadata: dict[str, Any] | None = None,
    role: str = "coldkey",
) -> None:
    """Save only the derived PQ seed; retain the ordinary linked public keyfile."""
    from .keyfiles import Keyfile

    if pq_key_type not in PQ_SCHEMES:
        raise ValueError(f"unsupported PQ migration scheme: {pq_key_type}")
    if role not in ("coldkey", "hotkey"):
        raise ValueError(f"role must be 'coldkey' or 'hotkey', got {role!r}")
    pub = _role_pub(source, role)
    address = pub.ss58_address
    secret_file, public_file = _role_files(destination, role)
    public_path = Path(public_file.path)
    secret_path = Path(secret_file.path)
    lock_dir = Path(destination.coldkey_file.path).parent
    with _wallet_directory_lock(lock_dir):
        previous = {
            path: path.read_bytes() if path.exists() else None
            for path in (public_path, secret_path)
        }
        public_overwrite = source is destination or overwrite
        if (
            not overwrite
            and source is not destination
            and (public_path.exists() or secret_path.exists())
        ):
            raise FileExistsError(
                f"refusing to overwrite existing PQ wallet files at {secret_file.path}"
            )
        modified: set[Path] = set()
        try:
            try:
                if role == "coldkey":
                    destination._set_coldkeypub(pub, overwrite=public_overwrite)
                else:
                    public_path.parent.mkdir(parents=True, exist_ok=True)
                    secret_path.parent.mkdir(parents=True, exist_ok=True)
                    destination._set_hotkeypub(pub, overwrite=public_overwrite)
            except FileExistsError:
                raise
            except BaseException:
                if public_overwrite or previous[public_path] is not None or public_path.exists():
                    modified.add(public_path)
                raise
            else:
                modified.add(public_path)

            try:
                key.save(
                    secret_file.path,
                    password,
                    ss58_decode(address),
                    overwrite,
                )
            except FileExistsError:
                raise
            except BaseException:
                if overwrite or previous[secret_path] is not None or secret_path.exists():
                    modified.add(secret_path)
                raise
            else:
                modified.add(secret_path)

            data = json.loads(public_path.read_text())
            if pq_key_type == "p384-rolling":
                rolling = key.p384_rolling_keypair(0)
                data.pop("pqPublicKey", None)
                data.update(
                    pqInitialCommitment="0x" + bytes(rolling.commitment).hex(),
                    pqTransitionCommitment=commitment(bytes(key.public_key), "MlDsa65"),
                    pqKeyType=pq_key_type,
                )
            else:
                data.pop("pqInitialCommitment", None)
                data.pop("pqTransitionCommitment", None)
                data.update(
                    pqPublicKey="0x" + bytes(key.public_key).hex(),
                    pqKeyType=pq_key_type,
                )
            if extra_public_metadata:
                data.update(extra_public_metadata)
            Keyfile(str(public_path))._write_data(json.dumps(data).encode(), overwrite=True)
        except BaseException:
            _rollback_modified_files(modified, previous, secret_path)
            raise


def migration_transaction_payload(account: bytes, payload: bytes) -> bytes:
    """Sign a PqKeys extrinsic for its permanent AccountId32."""
    if len(account) != 32:
        raise ValueError("PQ migration signer requires a 32-byte AccountId")
    return b"bittensor/pq-keys/account-tx/v2" + bytes(account) + payload


def _migration_signing_payload(account: bytes, unsigned) -> bytes:
    if unsigned.public_key != account:
        raise ValueError("Prepared PQ transaction belongs to a different account")
    fields = unsigned.call_data + unsigned.included_in_extrinsic + unsigned.included_in_signed_data
    return migration_transaction_payload(account, fields)


def migration_signature_length(scheme: str) -> int:
    return 32 + _PQ_SIGNATURE_LEN[scheme]


def local_binding(wallet: Wallet, role: str = "coldkey") -> tuple[bool, bool, str | None]:
    """(PQ signing keyfile present, public link metadata valid, fingerprint)."""
    scheme = wallet_scheme(wallet) if role == "coldkey" else wallet_scheme(wallet, role)
    if scheme not in PQ_SCHEMES:
        return False, False, None
    try:
        secret_file, _ = _role_files(wallet, role)
        has_secret = Path(secret_file.path).is_file()
    except (AttributeError, OSError, TypeError):
        has_secret = False
    if not has_secret:
        return False, False, None
    data = (
        wallet_public_metadata(wallet)
        if role == "coldkey"
        else wallet_public_metadata(wallet, role)
    )
    if not data:
        return True, False, None
    if scheme == "p384-rolling":
        raw_commitment = data.get("pqInitialCommitment")
        if raw_commitment is None:
            return True, False, None
        try:
            digest = public_bytes(raw_commitment)
            return True, len(digest) == 32, None
        except (ValueError, TypeError):
            return True, False, None
    public = data.get("pqPublicKey")
    if public is None:
        return True, False, None
    try:
        pub = public_bytes(public)
        return True, bool(pub), fingerprint(pub) if pub else None
    except (ValueError, TypeError):
        return True, False, None


def save_migrated_rotating_wallet(
    rotating_keypair: Keypair,
    destination: Wallet,
    password: str,
    *,
    overwrite: bool = False,
    extra_public_metadata: dict[str, Any] | None = None,
    role: str = "coldkey",
) -> None:
    """Save a standard HashedAccounts V1 rotating wallet bound in place to a permanent account."""
    from .keyfiles import Keyfile
    from .sp_core import encrypt_keyfile_data, serialized_keypair_to_keyfile_data

    if role not in ("coldkey", "hotkey"):
        raise ValueError(f"role must be 'coldkey' or 'hotkey', got {role!r}")
    if rotating_keypair.crypto_type not in (wallets.CRYPTO_HASHED, wallets.CRYPTO_HASHED_ED25519):
        raise ValueError("migrated rotating wallet requires hashed-sr25519 or hashed-ed25519")
    secret_file, public_file = _role_files(destination, role)
    public_path = Path(public_file.path)
    secret_path = Path(secret_file.path)
    lock_dir = Path(destination.coldkey_file.path).parent
    with _wallet_directory_lock(lock_dir):
        previous = {
            path: path.read_bytes() if path.exists() else None
            for path in (public_path, secret_path)
        }
        if not overwrite and (public_path.exists() or secret_path.exists()):
            raise FileExistsError(
                f"refusing to overwrite existing wallet files at {secret_file.path}"
            )
        modified: set[Path] = set()
        try:
            public_path.parent.mkdir(parents=True, exist_ok=True)
            secret_path.parent.mkdir(parents=True, exist_ok=True)
            secret_plain = bytes(serialized_keypair_to_keyfile_data(rotating_keypair))
            encrypted = bytes(encrypt_keyfile_data(secret_plain, password))
            try:
                Keyfile(str(secret_path))._write_data(encrypted, overwrite=overwrite)
            except FileExistsError:
                raise
            except BaseException:
                if overwrite or previous[secret_path] is not None or secret_path.exists():
                    modified.add(secret_path)
                raise
            else:
                modified.add(secret_path)

            pub_kp = rotating_keypair.public_only()
            pub_data = json.loads(bytes(serialized_keypair_to_keyfile_data(pub_kp)).decode("utf-8"))
            if extra_public_metadata:
                pub_data.update(extra_public_metadata)
            try:
                Keyfile(str(public_path))._write_data(
                    json.dumps(pub_data).encode("utf-8"), overwrite=True
                )
            except FileExistsError:
                raise
            except BaseException:
                if overwrite or previous[public_path] is not None or public_path.exists():
                    modified.add(public_path)
                raise
            else:
                modified.add(public_path)
        except BaseException:
            _rollback_modified_files(modified, previous, secret_path)
            raise


def runtime_pq_scheme(scheme: str) -> str:
    """Return the runtime ``PqScheme`` enum variant name for direct PQ binding."""
    normalized = normalize_scheme(scheme)
    if normalized not in _PQ_RUNTIME_SCHEME:
        raise ValueError(
            f"unsupported PQ scheme: {scheme!r} "
            "(expected ml-dsa-44, ml-dsa-65, or slh-dsa-shake-128s)"
        )
    return _PQ_RUNTIME_SCHEME[normalized]


def validate_pq_public_key(scheme: str, pq_public: bytes | str) -> tuple[str, str, bytes]:
    """Validate a direct PQ scheme and public key bytes.

    Returns ``(cli_scheme, runtime_scheme, public_key_bytes)``.
    """
    cli_scheme = normalize_scheme(scheme)
    rt_scheme = runtime_pq_scheme(cli_scheme)
    try:
        raw = public_bytes(pq_public)
    except (ValueError, TypeError) as error:
        raise ValueError(f"invalid PQ public key encoding: {error}") from error
    expected_len = _PQ_PUBLIC_KEY_LEN[cli_scheme]
    if len(raw) != expected_len:
        raise ValueError(
            f"{cli_scheme} public key must be exactly {expected_len} bytes (got {len(raw)})"
        )
    return cli_scheme, rt_scheme, raw


def parse_recovery_target(target: str) -> tuple[str, dict[str, bytes], bytes, str]:
    """Parse an SS58 native address or 0x EVM H160 into a runtime ``RecoveryTarget`` value.

    Returns ``(target_kind, scale_variant, raw_bytes, normalized_display)``.
    """
    from .evm.addresses import normalize_h160
    from .sp_core import ss58_encode

    text = target.strip()
    if text.startswith("0X"):
        text = "0x" + text[2:]
    if text.startswith("0x") or (
        len(text) == 40 and all(ch in "0123456789abcdefABCDEF" for ch in text)
    ):
        h160_hex = normalize_h160(text)
        raw = bytes.fromhex(h160_hex[2:])
        if raw == bytes(20):
            raise ValueError("zero H160 address cannot be recovered")
        return "H160", {"H160": raw}, raw, h160_hex
    try:
        raw = bytes(ss58_decode(text))
    except Exception as error:
        raise ValueError(
            f"target must be a valid SS58 address or 0x EVM H160 address: {target!r}"
        ) from error
    if len(raw) != 32 or raw == bytes(32):
        raise ValueError("zero or invalid SS58 native account cannot be recovered")
    return "Native", {"Native": raw}, raw, ss58_encode(raw, 42)


def build_governance_recover_call(target: str, scheme: str, pq_public: bytes | str):
    """Build a ``PqKeys.governance_recover`` runtime call for sudo/root dispatch."""
    from . import calls

    _, target_variant, _, _ = parse_recovery_target(target)
    cli_scheme, rt_scheme, raw_public = validate_pq_public_key(scheme, pq_public)
    if cli_scheme not in GOVERNANCE_RECOVERY_SCHEMES:
        raise ValueError(
            f"unsupported governance recovery PQ scheme: {scheme!r} "
            "(expected ml-dsa-65 or slh-dsa-shake-128s)"
        )
    return calls.PqKeys.governance_recover(
        target=target_variant,
        scheme=rt_scheme,
        pq_public=raw_public,
    )


async def resolve_h160_mapped_account(substrate: Any, address: str) -> tuple[str, bool]:
    """Resolve an H160 to its active native account at a finalized block, honoring
    ``HashedAccounts.EvmAliases``.

    Propagates RPC/storage lookup errors instead of falling back to the legacy mapping
    so governance recovery cannot save a wallet for the wrong native account.
    Returns ``(mapped_ss58, is_evm_alias)``.
    """
    from .evm.addresses import normalize_h160
    from .seed_migration import normalize_account_value
    from .sp_core import ss58_encode

    h160_hex = normalize_h160(address)
    h160_bytes = bytes.fromhex(h160_hex[2:])
    legacy = ss58_encode(hashlib.blake2b(b"evm:" + h160_bytes, digest_size=32).digest(), 42)
    if not hasattr(substrate, "query"):
        raise RuntimeError(
            "cannot resolve HashedAccounts.EvmAliases: substrate client has no query method"
        )
    block_hash = None
    if hasattr(substrate, "get_chain_finalised_head"):
        block_hash = await substrate.get_chain_finalised_head()
    if block_hash is not None:
        try:
            alias_owner = await substrate.query(
                "HashedAccounts", "EvmAliases", [h160_hex], block_hash=block_hash
            )
        except TypeError:
            alias_owner = await substrate.query("HashedAccounts", "EvmAliases", [h160_hex])
    else:
        alias_owner = await substrate.query("HashedAccounts", "EvmAliases", [h160_hex])
    resolved_alias = normalize_account_value(alias_owner)
    if resolved_alias is not None:
        return resolved_alias, True
    return legacy, False


def save_recovered_wallet(
    key,
    target_ss58: str,
    destination: Wallet,
    password: str,
    *,
    pq_key_type: str = "ml-dsa-65",
    overwrite: bool = False,
    h160: str | None = None,
    evm_alias: bool = False,
    role: str = "coldkey",
) -> None:
    """Save an encrypted PQ wallet linked to a recovered SS58 / H160 / Safe / EvmAlias account."""
    from types import SimpleNamespace

    from .evm.addresses import normalize_h160

    cli_scheme = normalize_scheme(pq_key_type)
    if cli_scheme not in GOVERNANCE_RECOVERY_SCHEMES:
        raise ValueError(
            f"unsupported governance recovery PQ scheme: {pq_key_type!r} "
            "(expected ml-dsa-65 or slh-dsa-shake-128s)"
        )
    pub = Keypair(ss58_address=target_ss58)
    linked = SimpleNamespace(coldkeypub=pub, hotkeypub=pub)
    extra: dict[str, Any] | None = None
    if h160 is not None:
        extra = {"h160": normalize_h160(h160)}
        if evm_alias:
            extra["evmAlias"] = True
    save_wallet(
        key,
        linked,
        destination,
        password,
        pq_key_type=cli_scheme,
        overwrite=overwrite,
        extra_public_metadata=extra,
        role=role,
    )
