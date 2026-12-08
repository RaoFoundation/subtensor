"""Deterministic ML-DSA-65, SLH-DSA, and rolling P-384 migration wallets."""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path
from typing import Any

import bittensor_core

from . import wallets
from .sp_core import Keypair, decrypt_keyfile_data, keyfile_data_is_encrypted, ss58_decode
from .wallet import Wallet

PQ_SCHEMES = ("ml-dsa-65", "slh-dsa-shake-128s", "p384-rolling")
_PQ_SIGNATURE_LEN = {"ml-dsa-65": 3309, "slh-dsa-shake-128s": 7856}
_PQ_VERSION = {"ml-dsa-65": 3, "slh-dsa-shake-128s": 6, "p384-rolling": 4}
_NO_MINI_SECRET = (
    "no base sr25519 mini secret is available (derived, hardware, expanded-key, or other key "
    "type); bind with a PQ key you control or transfer funds to a new PQ-capable wallet"
)


def normalize_scheme(scheme: str) -> str:
    """Convert a runtime SCALE enum variant name to its public metadata name."""
    return {
        "MlDsa65": "ml-dsa-65",
        "SlhDsaShake128s": "slh-dsa-shake-128s",
    }.get(scheme, scheme)


def keypair_class(scheme: str):
    if scheme in ("ml-dsa-65", "p384-rolling"):
        return bittensor_core.PqMigrationKeypair
    if scheme == "slh-dsa-shake-128s":
        return bittensor_core.SlhPqMigrationKeypair
    raise ValueError(f"unsupported PQ migration scheme: {scheme}")


def recover_rolling_keypair(seed: bytes, expected: bytes, hint: int | None = None):
    """Recover a P-384 rolling keypair with adaptive scan expansion beyond 1,024."""
    limit = max(1024, (hint or 0) + 1024)
    max_limit = 1_048_576
    while True:
        try:
            return bittensor_core.P384RollingKeypair.recover(seed, expected, limit)
        except ValueError:
            if limit >= max_limit:
                raise
            limit = min(limit * 2, max_limit)


def wallet_scheme(wallet: Wallet) -> str | None:
    try:
        return json.loads(Path(wallet.coldkeypub_file.path).read_text()).get("pqKeyType")
    except (AttributeError, OSError, ValueError, TypeError):
        return None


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
    return role == "coldkey" and wallet_scheme(wallet) in PQ_SCHEMES


def _read_stdin_secret() -> bytes:
    import sys

    encoded = sys.stdin.readline().strip()
    if not re.fullmatch(r"(?:0x)?[0-9a-fA-F]{64}", encoded):
        raise ValueError("--seed-stdin requires exactly 32 hex bytes")
    return bytes.fromhex(encoded.removeprefix("0x"))


def mini_secret(wallet: Wallet, coldkey: Any, *, seed_stdin: bool = False) -> bytes:
    """Recover and authenticate a base sr25519 mini secret."""
    if coldkey.crypto_type != wallets.CRYPTO_SR25519:
        raise ValueError(_NO_MINI_SECRET)
    mini = _read_stdin_secret() if seed_stdin else None
    if mini is None:
        raw = Path(wallet.coldkey_file.path).read_bytes()
        if keyfile_data_is_encrypted(raw):
            password = wallets.resolve_wallet_password(wallet)
            if password is None:
                from .keyfiles import resolve_key_password

                password = resolve_key_password(prompt="Enter coldkey password: ")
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
                raise ValueError(_NO_MINI_SECRET) from error
    if mini is None or Keypair.create_from_seed(mini).ss58_address != coldkey.ss58_address:
        raise ValueError(
            _NO_MINI_SECRET
            if mini is None
            else "mini secret does not reproduce this wallet's sr25519 address"
        )
    return mini


def unlock_pq_signer(wallet: Wallet, **unlock_options):
    password = wallets.resolve_wallet_password(wallet, **unlock_options)
    if password is None:
        from .keyfiles import resolve_key_password

        password = resolve_key_password(prompt="Enter PQ wallet password: ")
    if password is None:
        raise ValueError("password required to decrypt PQ wallet")
    scheme = wallet_scheme(wallet)
    if scheme not in PQ_SCHEMES:
        raise ValueError("wallet has no supported PQ migration link")
    signer_class = (
        bittensor_core.SlhPqMigrationSigner
        if scheme == "slh-dsa-shake-128s"
        else bittensor_core.PqMigrationSigner
    )
    return signer_class.from_keyfile(
        wallet.coldkey_file.path, password, ss58_decode(wallet.coldkeypub.ss58_address)
    )


class PqMigrationSigner:
    """SDK signer for the original account and its bound PQ key."""

    is_pq_migration = True
    is_p384_rolling = False

    def __init__(self, wallet: Wallet, **unlock_options):
        self.scheme = wallet_scheme(wallet)
        if self.scheme not in PQ_SCHEMES:
            raise ValueError("wallet has no supported PQ migration link")
        self.crypto_type = _PQ_VERSION[self.scheme]
        self.is_p384_rolling = self.scheme == "p384-rolling"
        self.ss58_address = wallet.coldkeypub.ss58_address
        self._unlock_options = unlock_options
        self._wallet = wallet
        self._signer = None
        self._rolling_seed = None
        self.cached_index = 0

    def _unlock(self):
        if self._signer is None:
            options = dict(self._unlock_options)
            if options.get("password") is None:
                from .keyfiles import resolve_key_password

                password = wallets.resolve_wallet_password(self._wallet, **options)
                if password is None:
                    password = resolve_key_password(prompt="Enter PQ wallet password: ")
                if password is None:
                    raise ValueError("password required to decrypt PQ wallet")
                options = {"password": password}
            self._signer = unlock_pq_signer(self._wallet, **options)
        return self._signer

    @property
    def public_key(self) -> bytes:
        return bytes(ss58_decode(self.ss58_address))

    def _rolling_recovery_seed(self) -> bytes:
        """Retain the migration signer's seed when authority recovery replaces it."""
        if self._rolling_seed is None:
            self._rolling_seed = bytes(self._unlock().pq_seed)
        return self._rolling_seed

    @property
    def pq_public_key(self) -> bytes:
        if self.is_p384_rolling:
            seed = self._rolling_recovery_seed()
            return bytes(bittensor_core.P384RollingKeypair.from_mini_secret(seed, 0).public_key)
        return bytes(self._unlock().public_key)

    def sign(self, payload: bytes) -> bytes:
        # Full account-linked fields where required; the codec supplies the variant.
        if self.is_p384_rolling:
            signer = self._unlock()
            signed = bytes(signer.sign(payload))
            self.cached_index = signer.index + 1
            return signed
        if getattr(self, "is_pq_commitment_reveal", False):
            return bytes(self._unlock().sign_reveal(payload))
        return bytes(self._unlock().sign(payload))

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        """Sign the full payload; never apply the legacy 256-byte hash shortening."""
        payload = (
            unsigned.call_data + unsigned.included_in_extrinsic + unsigned.included_in_signed_data
        )
        return self.sign(payload)


async def verify_binding(substrate, signer) -> None:
    stored_commitment = await substrate.query("PqKeys", "PqCommitmentOf", [signer.ss58_address])
    if isinstance(stored_commitment, dict):
        if signer.scheme == "slh-dsa-shake-128s":
            raise ValueError("SLH migration requires an account binding, not a commitment")
        algorithm = stored_commitment.get("alg")
        algorithm = algorithm if isinstance(algorithm, str) else next(iter(algorithm), None)
        if signer.is_p384_rolling:
            if algorithm not in ("P384Rolling", "p384Rolling"):
                raise ValueError(f"on-chain commitment is {algorithm}, not P384Rolling")
            seed = signer._rolling_recovery_seed()
            expected = public_bytes(stored_commitment["hash"])
            signer._signer = recover_rolling_keypair(seed, expected, signer.cached_index)
            signer.cached_index = signer._signer.index
            return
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
    if public_bytes(bound["public"]) != signer.pq_public_key:
        raise ValueError("local PQ key does not match the on-chain binding")
    signer.is_pq_commitment_reveal = False
    signer.crypto_type = _PQ_VERSION[signer.scheme]


def save_wallet(
    key,
    source: Wallet,
    destination: Wallet,
    password: str,
    *,
    pq_key_type: str = "ml-dsa-65",
    overwrite: bool = False,
    extra_public_fields: dict[str, object] | None = None,
) -> None:
    """Save only the derived PQ seed; retain the ordinary linked public keyfile."""
    from .keyfiles import Keyfile

    if pq_key_type not in PQ_SCHEMES:
        raise ValueError(f"unsupported PQ migration scheme: {pq_key_type}")
    address = source.coldkeypub.ss58_address
    public_path = Path(destination.coldkeypub_file.path)
    secret_path = Path(destination.coldkey_file.path)
    previous = {
        path: path.read_bytes() if path.exists() else None for path in (public_path, secret_path)
    }
    public_overwrite = source is destination or overwrite
    try:
        destination._set_coldkeypub(source.coldkeypub, overwrite=public_overwrite)
        key.save(
            destination.coldkey_file.path,
            password,
            ss58_decode(address),
            overwrite,
        )
        data = json.loads(public_path.read_text())
        if pq_key_type == "p384-rolling":
            seed = bytes(key.pq_seed_bytes)
            key = bittensor_core.P384RollingKeypair.from_mini_secret(seed, 0)
        data.update(pqPublicKey="0x" + bytes(key.public_key).hex(), pqKeyType=pq_key_type)
        if extra_public_fields:
            data.update(extra_public_fields)
        Keyfile(str(public_path))._write_data(json.dumps(data).encode(), overwrite=True)
    except BaseException:
        for path, contents in previous.items():
            if contents is None:
                path.unlink(missing_ok=True)
            else:
                Keyfile(str(path))._write_data(contents, overwrite=True)
        raise


def migration_signature_length(scheme: str) -> int:
    return 32 + _PQ_SIGNATURE_LEN[scheme]


def local_binding(wallet: Wallet) -> tuple[bool, bool, str | None]:
    """(PQ keyfile present, public key matches the public link, fingerprint)."""
    if not is_pq_wallet(wallet):
        return False, False, None
    try:
        public = json.loads(Path(wallet.coldkeypub_file.path).read_text()).get("pqPublicKey")
        return True, public is not None, fingerprint(public_bytes(public)) if public else None
    except (OSError, ValueError):
        return True, False, None
