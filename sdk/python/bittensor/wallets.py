"""Thin conveniences over the native Bittensor wallet implementation.

Key management lives in :mod:`bittensor.wallet` and :mod:`bittensor.keyfiles`.
This module adds helpers for the common create / regenerate / list flows.
"""

from __future__ import annotations

import json
import os
import re
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

from ._transport.codec import is_valid_ss58_address
from .keyfiles import Keypair, WrongPasswordError, resolve_key_password
from .settings import SS58_FORMAT
from .sp_core import (
    CLASSICAL_HASHED_CRYPTO_TYPES,
    CRYPTO_ECDSA,
    CRYPTO_ED25519,
    CRYPTO_FALCON512,
    CRYPTO_FALCON512_HASHED,
    CRYPTO_FALCON1024,
    CRYPTO_FALCON1024_HASHED,
    CRYPTO_HASHED,
    CRYPTO_HASHED_ED25519,
    CRYPTO_MLDSA65,
    CRYPTO_MLDSA65_FIXED,
    CRYPTO_SR25519,
    FALCON512_CRYPTO_TYPES,
    FALCON1024_CRYPTO_TYPES,
    MLDSA_CRYPTO_TYPES,
    PQ_CRYPTO_TYPES,
    account_crypto_type,
)
from .sp_core import FIXED_PQ_CRYPTO_TYPES as FIXED_PQ_CRYPTO_TYPES
from .sp_core import HASHED_CRYPTO_TYPES as HASHED_CRYPTO_TYPES
from .sp_core import REGISTERED_CRYPTO_TYPES as REGISTERED_CRYPTO_TYPES
from .sp_core import (
    descriptor_requires_upfront_registration as descriptor_requires_upfront_registration,
)
from .sp_core import is_off_curve as is_off_curve
from .sp_core import is_rotating_crypto as is_rotating_crypto
from .sp_core import requires_registration as requires_registration
from .sp_core import requires_upfront_registration as requires_upfront_registration
from .wallet import (
    DEFAULT_WALLET_PATH,
    Wallet,
    _cleanup_backups,
    _keyfile_inode,
    _wallet_directory_lock,
)

CRYPTO_TYPE_NAMES: dict[int, str] = {
    CRYPTO_ED25519: "ed25519",
    CRYPTO_SR25519: "sr25519",
    CRYPTO_ECDSA: "ecdsa",
    CRYPTO_HASHED: "hashed",
    CRYPTO_HASHED_ED25519: "hashed-ed25519",
    CRYPTO_MLDSA65: "mldsa65",
    CRYPTO_MLDSA65_FIXED: "ms",
    CRYPTO_FALCON512: "falcon512",
    CRYPTO_FALCON512_HASHED: "hashed-falcon512",
    CRYPTO_FALCON1024: "falcon1024",
    CRYPTO_FALCON1024_HASHED: "hashed-falcon1024",
}
_NAME_TO_CRYPTO_TYPE: dict[str, int] = {name: code for code, name in CRYPTO_TYPE_NAMES.items()}
_NAME_TO_CRYPTO_TYPE.update(
    {
        "ed": CRYPTO_ED25519,
        "sr": CRYPTO_SR25519,
        "ec": CRYPTO_ECDSA,
        "secp256k1": CRYPTO_ECDSA,
        "ml-dsa-65": CRYPTO_MLDSA65,
        "mldsa": CRYPTO_MLDSA65,
        "ml-dsa": CRYPTO_MLDSA65_FIXED,
        "falcon-512": CRYPTO_FALCON512,
        "falcon-1024": CRYPTO_FALCON1024,
    }
)
DEFAULT_CRYPTO_TYPE = CRYPTO_SR25519


def is_bittensor_address(value: str) -> bool:
    """True when ``value`` is a valid ss58 address in Bittensor's format.

    The canonical address check for user-supplied input: pinned to the
    network's ss58 format so an address pasted from another Substrate chain
    (same key, different checksum prefix) is rejected instead of silently
    accepted.
    """
    return is_valid_ss58_address(value, SS58_FORMAT)


def parse_crypto_type(value: str, account_type: str | None = None) -> int:
    """Parse a wallet scheme, its short name (ed/sr), or its numeric identifier."""
    normalized = value.strip().lower()
    if normalized in _NAME_TO_CRYPTO_TYPE:
        return account_crypto_type(_NAME_TO_CRYPTO_TYPE[normalized], account_type)
    if normalized.isdigit():
        code = int(normalized)
        if code in CRYPTO_TYPE_NAMES:
            return account_crypto_type(code, account_type)
    raise ValueError(
        f"unknown crypto type {value!r}; expected one of: {', '.join(CRYPTO_TYPE_NAMES.values())}"
    )


def account_type_name(crypto_type: int | None) -> str:
    return "hashed" if crypto_type in HASHED_CRYPTO_TYPES else "standard"


def signing_scheme_name(crypto_type: int | None) -> str:
    if crypto_type in (None, CRYPTO_HASHED, CRYPTO_SR25519):
        return "sr25519"
    if crypto_type in (CRYPTO_HASHED_ED25519, CRYPTO_ED25519):
        return "ed25519"
    if crypto_type == CRYPTO_ECDSA:
        return "ecdsa"
    if crypto_type in MLDSA_CRYPTO_TYPES:
        return "mldsa65"
    if crypto_type in FALCON512_CRYPTO_TYPES:
        return "falcon512"
    if crypto_type in FALCON1024_CRYPTO_TYPES:
        return "falcon1024"
    return format_crypto_type(crypto_type)


def format_crypto_type(crypto_type: int | None) -> str:
    """Human-readable crypto scheme name; legacy keyfiles without a type default to sr25519."""
    if crypto_type is None:
        return CRYPTO_TYPE_NAMES[DEFAULT_CRYPTO_TYPE]
    return CRYPTO_TYPE_NAMES.get(crypto_type, f"unknown({crypto_type})")


def resolve_wallet_password(
    wallet: Wallet,
    *,
    password: str | None = None,
    password_file: str | None = None,
    macos_prompt: bool = False,
    keychain: bool = False,
) -> str | None:
    """Resolve a coldkey password for non-interactive unlock.

    Precedence (first match wins):
    1. explicit ``password`` argument (SDK / tests)
    2. ``BT_WALLET_PASSWORD`` environment variable (Doppler-friendly)
    3. per-wallet env from ``BT_PW__...`` (see :func:`keyfiles.resolve_key_password`)
    4. ``password_file`` argument or ``BT_WALLET_PASSWORD_FILE`` env (one line)
    5. macOS Keychain (``--keychain-password``)
    6. native macOS password dialog (``--macos-password``)
    7. ``None`` — prompts interactively if the key is encrypted
    """
    if password:
        return password
    env_password = os.getenv("BT_WALLET_PASSWORD")
    if env_password:
        return env_password
    native = resolve_key_password(
        None,
        env_var_name=wallet.coldkey_file.env_var_name(),
        allow_prompt=False,
    )
    if native:
        return native
    path = password_file or os.getenv("BT_WALLET_PASSWORD_FILE")
    if path:
        try:
            return Path(path).expanduser().read_text().strip()
        except OSError as error:
            raise ValueError(f"cannot read wallet password file {path!r}: {error}") from error
    if keychain:
        from .macos_password import keychain_load

        stored = keychain_load(wallet.name)
        if stored:
            return stored
        if not macos_prompt:
            raise ValueError(
                f"no Keychain password for wallet {wallet.name!r}; "
                "run `btcli wallet keychain save -w "
                f"{wallet.name}`"
            )
    if macos_prompt:
        from .macos_password import prompt_password

        return prompt_password(
            title=f"Unlock {wallet.name} coldkey",
            message=f"Enter the password for wallet {wallet.name!r}.",
        )
    return None


def signing_keypair(
    wallet: Wallet,
    signer: str,
    *,
    password: str | None = None,
    password_file: str | None = None,
    macos_prompt: bool = False,
    keychain: bool = False,
):
    """Return the keypair that signs extrinsics, unlocking an encrypted coldkey if needed."""
    if signer not in ("coldkey", "hotkey"):
        raise ValueError(f"signer must be 'coldkey' or 'hotkey', got {signer!r}")
    if signer == "hotkey":
        return wallet.get_hotkey()
    pwd = resolve_wallet_password(
        wallet,
        password=password,
        password_file=password_file,
        macos_prompt=macos_prompt,
        keychain=keychain,
    )
    try:
        return wallet.get_coldkey(password=pwd)
    except WrongPasswordError as error:
        # Keep the message short — CLI layers add `help:` remediation. A long
        # Doppler/keychain essay here becomes an ugly traceback body when a
        # command forgets to catch ValueError (e.g. `wallet sign`).
        if keychain:
            raise ValueError(
                f"wrong password (keychain entry for wallet {wallet.name!r} "
                "did not decrypt the coldkey)"
            ) from error
        if macos_prompt and pwd is not None:
            raise ValueError(
                f"wrong password for wallet {wallet.name!r} "
                "(--macos-password does not change the wallet password)"
            ) from error
        raise ValueError("wrong password") from error
    except OSError as error:
        raise ValueError(f"could not unlock coldkey: {error}") from error


def sign_message(
    message: str,
    *,
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    use: str = "coldkey",
    password: str | None = None,
    password_file: str | None = None,
    macos_prompt: bool = False,
    keychain: bool = False,
    hashed_generation: int | None = None,
) -> dict[str, str]:
    """Sign a message with a wallet key; returns the signer address and bare-hex signature.

    ``use`` selects the key: "coldkey" (unlocks if encrypted) or "hotkey".
    Signs the exact utf-8 bytes of ``message``. The signature is lowercase hex
    without a ``0x`` prefix — the same framing classic ``btcli wallet sign``
    printed — so paste-into-verifier flows keep working.
    """
    wallet = Wallet(name=name, hotkey=hotkey, path=path)
    keypair = signing_keypair(
        wallet,
        use,
        password=password,
        password_file=password_file,
        macos_prompt=macos_prompt,
        keychain=keychain,
    )
    return sign_message_key(message, keypair, hashed_generation=hashed_generation)


def sign_message_key(
    message: str,
    keypair: Keypair,
    *,
    hashed_generation: int | None = None,
) -> dict[str, str]:
    """Sign with an unlocked key; a classical hashed key needs its finalized generation."""
    if keypair.crypto_type in PQ_CRYPTO_TYPES:
        raise ValueError("post-quantum arbitrary message signing is not supported")
    if keypair.crypto_type in CLASSICAL_HASHED_CRYPTO_TYPES:
        if hashed_generation is None or hashed_generation < 1:
            raise ValueError(
                "hashed message signing requires a finalized transaction "
                "retiring generation zero first"
            )
        keypair = keypair.at_generation(hashed_generation)
    signature = keypair.sign(message.encode())
    return {"ss58": keypair.ss58_address, "signature": bytes(signature).hex()}


def verify_message(
    message: str,
    signature: str,
    ss58_address: str,
    crypto_type: int | None = None,
) -> bool:
    """Verify using a trusted scheme, never one inferred from the signature.

    Receiving addresses bind their descriptor's scheme. Bare SS58 addresses
    require ``crypto_type`` from trusted configuration or the account registry.
    Post-quantum schemes have no message signatures and raise ``ValueError``
    unless a caller-supplied classical ``crypto_type`` already rejects the
    address as a scheme mismatch.
    """
    from .receiving import parse_recipient

    if crypto_type in PQ_CRYPTO_TYPES:
        raise ValueError("post-quantum message verification is not supported")
    try:
        recipient = parse_recipient(ss58_address)
        descriptor_key = (
            Keypair.from_hashed_descriptor(recipient.descriptor)
            if recipient.descriptor is not None
            else None
        )
    except (ValueError, TypeError):
        return False
    if descriptor_key is not None:
        if crypto_type is not None and crypto_type != descriptor_key.crypto_type:
            return False
        if descriptor_key.crypto_type in PQ_CRYPTO_TYPES:
            raise ValueError("post-quantum message verification is not supported")
    elif crypto_type is None:
        raise ValueError(
            "bare SS58 verification requires a trusted crypto_type "
            "(--crypto-type), or use a descriptor-bearing receiving address"
        )
    try:
        raw = bytes.fromhex(signature.removeprefix("0x"))
        verifier = (
            descriptor_key
            if descriptor_key is not None
            else Keypair(ss58_address=recipient.account, crypto_type=crypto_type)
        )
        return verifier.verify(message.encode(), raw)
    except (ValueError, TypeError):
        return False


def open_wallet(
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
) -> Wallet:
    """Return a Wallet handle (does not create keys)."""
    return Wallet(name=name, hotkey=hotkey, path=path)


def create(
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    n_words: int | None = None,
    use_password: bool = True,
    overwrite: bool = False,
    coldkey_crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
    hotkey_account_type: str | None = None,
    hotkey_crypto_type: int | None = None,
    on_mnemonic: Callable[[str, str], None] | None = None,
    off_curve: bool = True,
) -> Wallet:
    """Create a new coldkey and hotkey locally for ``name``/``hotkey``.

    Hashed keys must be registered with ``client.register_wallet`` using an
    existing funded payer before receiving funds or sharing their addresses.

    Both keys use ``coldkey_crypto_type`` unless ``hotkey_crypto_type`` is given.
    ``on_mnemonic`` receives ``("coldkey" | "hotkey", mnemonic)`` for each new
    key and replaces the default plain-stdout echo of the mnemonics.
    """
    # Resolve and validate both keys before either existing key can be replaced.
    coldkey_crypto_type = account_crypto_type(coldkey_crypto_type, account_type)
    hotkey_crypto_type = account_crypto_type(
        coldkey_crypto_type if hotkey_crypto_type is None else hotkey_crypto_type,
        account_type if hotkey_account_type is None else hotkey_account_type,
    )
    if (
        n_words is not None
        and n_words != 24
        and (coldkey_crypto_type in PQ_CRYPTO_TYPES or hotkey_crypto_type in PQ_CRYPTO_TYPES)
    ):
        raise ValueError("post-quantum wallets require a fresh 24-word mnemonic")
    wallet = Wallet(name=name, hotkey=hotkey, path=path)
    wallet_dir = Path(wallet.coldkey_file.path).parent
    with _wallet_directory_lock(wallet_dir):
        # Resolve all four interactive decisions before changing either pair.
        decisions = {}
        for keyfile in (
            wallet.coldkey_file,
            wallet.coldkeypub_file,
            wallet.hotkey_file,
            wallet.hotkeypub_file,
        ):
            key_path = Path(keyfile.path)
            if key_path.is_symlink():
                raise ValueError("paired wallet keyfiles cannot be symlinks")
            decisions[key_path] = (_keyfile_inode(key_path), keyfile._confirm_overwrite(overwrite))
        wallet._preapproved_overwrites = decisions

        cold_files = (wallet.coldkeypub_file, wallet.coldkey_file)
        backup_dir = Path(tempfile.mkdtemp(prefix=".wallet-create-backup.", dir=wallet_dir))
        backups: dict[Path, Path] = {}
        rollback_failed = False
        cold_env_name = wallet.coldkey_file.env_var_name()
        old_cold_env = os.environ.get(cold_env_name)
        old_save_to_env = wallet.coldkey_file.should_save_to_env
        try:
            for keyfile in cold_files:
                key_path = Path(keyfile.path)
                expected = decisions[key_path][0]
                if expected is not None:
                    if _keyfile_inode(key_path) != expected:
                        raise FileExistsError(f"wallet keyfile changed before backup: {key_path}")
                    backup = backup_dir / key_path.name
                    os.link(key_path, backup, follow_symlinks=False)
                    backups[key_path] = backup
                    if _keyfile_inode(backup) != expected:
                        raise FileExistsError(f"wallet keyfile changed during backup: {key_path}")
            wallet.create_new_coldkey(
                n_words=n_words,
                use_password=use_password,
                overwrite=overwrite,
                crypto_type=coldkey_crypto_type,
                on_mnemonic=(lambda m: on_mnemonic("coldkey", m)) if on_mnemonic else None,
                off_curve=off_curve,
            )
            wallet.create_new_hotkey(
                n_words=n_words,
                use_password=False,
                overwrite=overwrite,
                crypto_type=hotkey_crypto_type,
                on_mnemonic=(lambda m: on_mnemonic("hotkey", m)) if on_mnemonic else None,
                off_curve=off_curve,
            )
        except BaseException:
            for key_path, inode in reversed(wallet._last_cold_published):
                try:
                    if _keyfile_inode(key_path) != inode:
                        raise RuntimeError(f"keyfile changed concurrently: {key_path}")
                    backup = backups.get(key_path)
                    if backup is None:
                        key_path.unlink()
                    else:
                        os.replace(backup, key_path)
                except OSError as rollback_exc:
                    rollback_failed = True
                    raise RuntimeError(
                        f"could not restore {key_path}; backup remains in {backup_dir}"
                    ) from rollback_exc
                except RuntimeError:
                    rollback_failed = True
                    raise
            wallet._coldkey = None
            wallet._coldkeypub = None
            wallet.coldkey_file.should_save_to_env = old_save_to_env
            if old_cold_env is None:
                os.environ.pop(cold_env_name, None)
            else:
                os.environ[cold_env_name] = old_cold_env
            raise
        finally:
            wallet._preapproved_overwrites = None
            if not rollback_failed:
                _cleanup_backups(backup_dir, backups)
    return wallet


def regen_coldkey(
    mnemonic: str | None = None,
    name: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    seed: str | None = None,
    private_key: str | None = None,
    json: tuple[str, str] | None = None,
    use_password: bool = True,
    overwrite: bool = False,
    crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
    off_curve: bool = True,
) -> Wallet:
    """Regenerate a coldkey from a mnemonic, seed, private key, or encrypted JSON."""
    wallet = Wallet(name=name, path=path)
    # suppress=True stops the wallet lib from echoing the mnemonic back to stdout;
    # the caller already supplied it, so reprinting only widens secret exposure.
    wallet.regenerate_coldkey(
        mnemonic=mnemonic,
        seed=seed,
        private_key=private_key,
        json=json,
        use_password=use_password,
        overwrite=overwrite,
        suppress=True,
        crypto_type=account_crypto_type(crypto_type, account_type),
        off_curve=off_curve,
    )
    return wallet


def regen_hotkey(
    mnemonic: str | None = None,
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    seed: str | None = None,
    private_key: str | None = None,
    overwrite: bool = False,
    crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
    off_curve: bool = True,
) -> Wallet:
    """Regenerate a hotkey from a mnemonic, 32-byte hex seed, or 64-byte private key."""
    wallet = Wallet(name=name, hotkey=hotkey, path=path)
    wallet.regenerate_hotkey(
        mnemonic=mnemonic,
        seed=seed,
        private_key=private_key,
        use_password=False,
        overwrite=overwrite,
        suppress=True,
        crypto_type=account_crypto_type(crypto_type, account_type),
        off_curve=off_curve,
    )
    return wallet


def new_coldkey(
    name: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    n_words: int | None = None,
    use_password: bool = True,
    overwrite: bool = False,
    crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
    on_mnemonic: Callable[[str], None] | None = None,
    off_curve: bool = True,
) -> Wallet:
    """Create a new coldkey locally (does not create a hotkey).

    Register hashed keys with ``client.register_wallet(..., roles=("coldkey",))``
    before receiving funds or sharing their addresses.
    """
    wallet = Wallet(name=name, path=path)
    wallet.create_new_coldkey(
        n_words=n_words,
        use_password=use_password,
        overwrite=overwrite,
        crypto_type=account_crypto_type(crypto_type, account_type),
        on_mnemonic=on_mnemonic,
        off_curve=off_curve,
    )
    return wallet


def new_hotkey(
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    n_words: int | None = None,
    overwrite: bool = False,
    crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
    on_mnemonic: Callable[[str], None] | None = None,
    off_curve: bool = True,
) -> Wallet:
    """Create a new hotkey locally in an existing wallet.

    Register hashed keys with ``client.register_wallet(..., roles=("hotkey",))``
    before receiving funds or sharing their addresses.
    """
    wallet = Wallet(name=name, hotkey=hotkey, path=path)
    wallet.create_new_hotkey(
        n_words=n_words,
        use_password=False,
        overwrite=overwrite,
        crypto_type=account_crypto_type(crypto_type, account_type),
        on_mnemonic=on_mnemonic,
        off_curve=off_curve,
    )
    return wallet


def regen_coldkey_pub(
    ss58: str,
    public_key_hex: str | None = None,
    name: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    overwrite: bool = False,
    crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
) -> Wallet:
    wallet = Wallet(name=name, path=path)
    wallet.regenerate_coldkeypub(
        ss58_address=ss58,
        public_key=public_key_hex,
        overwrite=overwrite,
        suppress=True,
        crypto_type=account_crypto_type(crypto_type, account_type),
    )
    return wallet


def regen_hotkey_pub(
    ss58: str,
    public_key_hex: str | None = None,
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    *,
    overwrite: bool = False,
    crypto_type: int = DEFAULT_CRYPTO_TYPE,
    account_type: str | None = None,
) -> Wallet:
    wallet = Wallet(name=name, hotkey=hotkey, path=path)
    wallet.regenerate_hotkeypub(
        ss58_address=ss58,
        public_key=public_key_hex,
        overwrite=overwrite,
        suppress=True,
        crypto_type=account_crypto_type(crypto_type, account_type),
    )
    return wallet


def encrypt_message(
    message: str,
    recipient_ss58: str,
) -> dict[str, str]:
    """Encrypt a message for a recipient's ED25519 public key.

    Only ed25519 recipient keys work: encryption converts the public key to
    X25519, and sr25519 keys (the wallet default) are not valid ed25519 points.
    """
    try:
        ciphertext = Keypair.encrypt_for(recipient_ss58, message.encode("utf-8"))
    except ValueError as error:
        raise ValueError(
            f"cannot encrypt for {recipient_ss58}: the recipient public key is not "
            f"a valid ed25519 key ({error}); it is most likely sr25519, the wallet "
            "default scheme"
        ) from error
    return {"ciphertext": "0x" + ciphertext.hex(), "recipient": recipient_ss58}


def decrypt_message(
    ciphertext_hex: str,
    *,
    name: str = "default",
    hotkey: str = "default",
    path: str = DEFAULT_WALLET_PATH,
    use_hotkey: bool = False,
    password: str | None = None,
    password_file: str | None = None,
    macos_prompt: bool = False,
    keychain: bool = False,
) -> str:
    """Decrypt a 0x-hex ciphertext with the wallet's coldkey or hotkey."""
    wallet = Wallet(name=name, hotkey=hotkey, path=path)
    signer = "hotkey" if use_hotkey else "coldkey"
    keypair = signing_keypair(
        wallet,
        signer,
        password=password,
        password_file=password_file,
        macos_prompt=macos_prompt,
        keychain=keychain,
    )
    raw = bytes.fromhex(ciphertext_hex.removeprefix("0x"))
    return keypair.decrypt(raw).decode()


def _is_hotkey_companion_file(name: str) -> bool:
    """Lock artifacts and public companion files that live beside hotkeys but
    are not hotkeys themselves (``default.lock``, ``defaultpub.txt``)."""
    return name.endswith(".lock") or name.endswith("pub.txt")


_NATURAL_NAME_SPLIT = re.compile(r"(\d+)")


def natural_name_key(name: str) -> tuple[tuple[int, int | str], ...]:
    """Sort key for wallet / hotkey names with embedded numbers.

    Digit runs compare as integers (``coldkey2`` before ``coldkey10``); text
    runs compare case-insensitively. Each chunk is tagged so int and str
    chunks never raise ``TypeError`` when compared.
    """
    pieces: list[tuple[int, int | str]] = []
    for part in _NATURAL_NAME_SPLIT.split(name):
        if not part:
            continue
        if part.isdigit():
            pieces.append((0, int(part)))
        else:
            pieces.append((1, part.casefold()))
    return tuple(pieces)


def list_wallets(path: str = DEFAULT_WALLET_PATH) -> dict[str, list[str]]:
    """Map coldkey wallet name -> list of its hotkey names on disk."""
    root = Path(path).expanduser()
    if not root.is_dir():
        return {}
    out: dict[str, list[str]] = {}
    for coldkey_dir in sorted(root.iterdir(), key=lambda p: natural_name_key(p.name)):
        if not coldkey_dir.is_dir():
            continue
        hotkeys_dir = coldkey_dir / "hotkeys"
        hotkeys = (
            sorted(
                (
                    hk.name
                    for hk in hotkeys_dir.iterdir()
                    if hk.is_file() and not _is_hotkey_companion_file(hk.name)
                ),
                key=natural_name_key,
            )
            if hotkeys_dir.is_dir()
            else []
        )
        out[coldkey_dir.name] = hotkeys
    return out


@dataclass
class HotkeyInfo:
    name: str
    ss58: str | None = None
    crypto_type: int | None = None


@dataclass
class ColdkeyInfo:
    name: str
    ss58: str | None = None
    crypto_type: int | None = None
    hotkeys: list[HotkeyInfo] = field(default_factory=list)


def _read_keyfile(key_file: Path) -> tuple[str | None, int | None]:
    """Read ss58 address and crypto type from a keyfile without unlocking it."""
    try:
        data = json.loads(key_file.read_text())
    except (OSError, ValueError):
        return None, None
    if not isinstance(data, dict):
        return None, None
    address = data.get("ss58Address")
    ss58 = address if isinstance(address, str) else None
    raw_type = data.get("cryptoType", data.get("crypto_type"))
    crypto_type = raw_type if isinstance(raw_type, int) else None
    return ss58, crypto_type


def _read_ss58(key_file: Path) -> str | None:
    """Read the ss58 address from a keyfile without unlocking it."""
    ss58, _ = _read_keyfile(key_file)
    return ss58


def list_wallets_detailed(path: str = DEFAULT_WALLET_PATH) -> list[ColdkeyInfo]:
    """List coldkeys with their public ss58 address and hotkeys (name + ss58)."""
    root = Path(path).expanduser()
    if not root.is_dir():
        return []
    coldkeys: list[ColdkeyInfo] = []
    for coldkey_dir in sorted(root.iterdir(), key=lambda p: natural_name_key(p.name)):
        if not coldkey_dir.is_dir():
            continue
        ss58, crypto_type = _read_keyfile(coldkey_dir / "coldkeypub.txt")
        info = ColdkeyInfo(name=coldkey_dir.name, ss58=ss58, crypto_type=crypto_type)
        hotkeys_dir = coldkey_dir / "hotkeys"
        if hotkeys_dir.is_dir():
            for hk in sorted(hotkeys_dir.iterdir(), key=lambda p: natural_name_key(p.name)):
                if hk.is_file() and not _is_hotkey_companion_file(hk.name):
                    hk_ss58, hk_crypto = _read_keyfile(hk)
                    if hk_ss58 is None and hk_crypto is None:
                        hk_ss58, hk_crypto = _read_keyfile(hk.with_name(f"{hk.name}pub.txt"))
                    info.hotkeys.append(
                        HotkeyInfo(name=hk.name, ss58=hk_ss58, crypto_type=hk_crypto)
                    )
        coldkeys.append(info)
    return coldkeys
