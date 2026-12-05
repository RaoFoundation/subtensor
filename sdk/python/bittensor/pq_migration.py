"""Local ML-DSA-65 migration keys bound to an existing sr25519 account."""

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

_NO_MINI_SECRET = (
    "no base sr25519 mini secret is available (derived, hardware, expanded-key, or other key "
    "type); "
    "bind with a PQ key you control or transfer funds to a new PQ-capable wallet"
)


def fingerprint(public_key: bytes) -> str:
    return hashlib.blake2b(public_key, digest_size=32).hexdigest()[:16]


def public_bytes(value: Any) -> bytes:
    return bytes.fromhex(value.removeprefix("0x")) if isinstance(value, str) else bytes(value)


def is_pq_wallet(wallet: Wallet, role: str = "coldkey") -> bool:
    """Detect a linked PQ wallet from its public, unauthenticated metadata."""
    if role != "coldkey":
        return False
    try:
        return (
            json.loads(Path(wallet.coldkeypub_file.path).read_text()).get("pqKeyType")
            == "ml-dsa-65"
        )
    except (OSError, ValueError, TypeError):
        return False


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
    return bittensor_core.PqMigrationSigner.from_keyfile(
        wallet.coldkey_file.path, password, ss58_decode(wallet.coldkeypub.ss58_address)
    )


class PqMigrationSigner:
    """SDK signer for the original account and its bound PQ key."""

    crypto_type = bittensor_core.PQ_MIGRATION_SIGNATURE_VERSION
    is_pq_migration = True

    def __init__(self, wallet: Wallet, **unlock_options):
        self.ss58_address = wallet.coldkeypub.ss58_address
        self._unlock_options = unlock_options
        self._wallet = wallet
        self._signer = None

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

    @property
    def pq_public_key(self) -> bytes:
        return bytes(self._unlock().public_key)

    def sign(self, payload: bytes) -> bytes:
        # {signer, sig}; the codec adds variant 3 and the bounded-vec length.
        return bytes(self._unlock().sign(payload))

    def sign_unsigned_extrinsic(self, unsigned) -> bytes:
        """Sign the full payload; never apply the legacy 256-byte hash shortening."""
        payload = (
            unsigned.call_data
            + unsigned.included_in_extrinsic
            + unsigned.included_in_signed_data
        )
        return self.sign(payload)


async def verify_binding(substrate, signer) -> None:
    bound = await substrate.query("PqKeys", "PqKeyOf", [signer.ss58_address])
    if not isinstance(bound, dict) or bound.get("public") is None:
        raise ValueError("this address has no on-chain PQ key binding")
    if public_bytes(bound["public"]) != signer.pq_public_key:
        raise ValueError("local PQ key does not match the on-chain binding")


def save_wallet(key, source: Wallet, destination: Wallet, password: str) -> None:
    """Save only the derived PQ seed; retain the ordinary linked public keyfile."""
    address = source.coldkeypub.ss58_address
    destination._set_coldkeypub(source.coldkeypub, overwrite=False)
    try:
        key.save(destination.coldkey_file.path, password, ss58_decode(address))
        Path(destination.coldkey_file.path).chmod(0o600)
        public_path = Path(destination.coldkeypub_file.path)
        data = json.loads(public_path.read_text())
        data.update(pqPublicKey="0x" + bytes(key.public_key).hex(), pqKeyType="ml-dsa-65")
        public_path.write_text(json.dumps(data))
        public_path.chmod(0o600)
    except BaseException:
        Path(destination.coldkeypub_file.path).unlink(missing_ok=True)
        Path(destination.coldkey_file.path).unlink(missing_ok=True)
        raise


def local_binding(wallet: Wallet) -> tuple[bool, bool, str | None]:
    """(PQ keyfile present, public key matches the public link, fingerprint)."""
    if not is_pq_wallet(wallet):
        return False, False, None
    try:
        public = json.loads(Path(wallet.coldkeypub_file.path).read_text()).get("pqPublicKey")
        return True, public is not None, fingerprint(public_bytes(public)) if public else None
    except (OSError, ValueError):
        return True, False, None
