"""Parity tests for the in-repo ``bittensor_core.Keypair`` API."""

from __future__ import annotations

import pytest

bittensor_core = pytest.importorskip("bittensor_core")

CRYPTO_ED25519 = bittensor_core.CRYPTO_ED25519
CRYPTO_SR25519 = bittensor_core.CRYPTO_SR25519
Keypair = bittensor_core.Keypair


def test_create_from_uri_alice_address() -> None:
    kp = Keypair.create_from_uri("//Alice")
    assert kp.ss58_address == "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
    assert kp.crypto_type == CRYPTO_SR25519


def test_public_only_from_ss58_address() -> None:
    full = Keypair.create_from_uri("//Bob")
    public = Keypair(ss58_address=full.ss58_address)
    assert public.ss58_address == full.ss58_address
    assert bytes(public.public_key) == bytes(full.public_key)
    assert public.crypto_type == CRYPTO_SR25519


def test_sign_and_verify_roundtrip() -> None:
    kp = Keypair.create_from_uri("//Alice")
    message = b"hello substrate"
    signature = bytes(kp.sign(message))
    assert len(signature) == 64
    assert kp.verify(message, signature)


def test_public_only_verify() -> None:
    full = Keypair.create_from_uri("//Alice")
    message = b"verify-only"
    signature = bytes(full.sign(message))
    public = Keypair(ss58_address=full.ss58_address)
    assert public.verify(message, signature)


def test_generate_and_create_from_mnemonic() -> None:
    mnemonic = Keypair.generate_mnemonic()
    kp = Keypair.create_from_mnemonic(mnemonic)
    assert kp.ss58_address.startswith("5")
    assert len(bytes(kp.public_key)) == 32


def test_ed25519_encrypt_decrypt_roundtrip() -> None:
    mnemonic = (
        "abandon abandon abandon abandon abandon abandon abandon "
        "abandon abandon abandon abandon about"
    )
    kp = Keypair.create_from_mnemonic(mnemonic, CRYPTO_ED25519)
    message = b"secret message for testing"
    ciphertext = bytes(kp.encrypt(message))
    assert len(ciphertext) == len(message) + 48
    assert bytes(kp.decrypt(ciphertext)) == message


def test_encrypt_for_recipient() -> None:
    mnemonic = (
        "abandon abandon abandon abandon abandon abandon abandon "
        "abandon abandon abandon abandon about"
    )
    recipient = Keypair.create_from_mnemonic(mnemonic, CRYPTO_ED25519)
    sender = Keypair.create_from_mnemonic(Keypair.generate_mnemonic(), CRYPTO_ED25519)
    message = b"hello recipient"
    ciphertext = bytes(Keypair.encrypt_for(recipient.ss58_address, message, CRYPTO_ED25519))
    assert bytes(recipient.decrypt(ciphertext)) == message
    with pytest.raises(ValueError, match="decryption failed"):
        sender.decrypt(ciphertext)


def test_encrypt_for_rejects_sr25519_recipient() -> None:
    sr25519_recipient = Keypair.create_from_uri("//Alice")
    with pytest.raises(ValueError, match="ed25519"):
        Keypair.encrypt_for(sr25519_recipient.ss58_address, b"hello", CRYPTO_SR25519)


# secp256k1 generator point G, compressed.
_ECDSA_PUBKEY = bytes.fromhex("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")


def test_ecdsa_crypto_type_is_multisignature_index() -> None:
    from bittensor import sp_core

    assert sp_core.CRYPTO_ECDSA == bittensor_core.CRYPTO_ECDSA == 2


def test_key_and_signature_lengths() -> None:
    from bittensor import sp_core

    assert sp_core.ECDSA_PUBLIC_KEY_LEN == 33
    assert sp_core.ED25519_SIGNATURE_LEN == 64
    assert sp_core.SR25519_SIGNATURE_LEN == 64
    assert sp_core.ECDSA_SIGNATURE_LEN == 65


def test_ecdsa_ss58_is_blake2_256_of_compressed_pubkey() -> None:
    import hashlib

    from bittensor import sp_core

    account = hashlib.blake2b(_ECDSA_PUBKEY, digest_size=32).digest()
    assert sp_core.ecdsa_account_id(_ECDSA_PUBKEY) == account
    assert sp_core.ecdsa_ss58_encode(_ECDSA_PUBKEY) == sp_core.ss58_encode(account, 42)
    assert sp_core.ecdsa_ss58_encode(_ECDSA_PUBKEY, 0) == sp_core.ss58_encode(account, 0)
    assert sp_core.ss58_decode(sp_core.ecdsa_ss58_encode(_ECDSA_PUBKEY)) == account


@pytest.mark.parametrize(
    "bad", [_ECDSA_PUBKEY[1:], b"\x04" + _ECDSA_PUBKEY[1:], b"\x04" + bytes(64)]
)
def test_ecdsa_ss58_rejects_non_compressed_keys(bad: bytes) -> None:
    from bittensor import sp_core

    with pytest.raises(ValueError):
        sp_core.ecdsa_ss58_encode(bad)


def test_rejects_legacy_public_keys_distinguishes_classical_and_fixed_pq() -> None:
    from bittensor import sp_core

    ed = Keypair.create_from_uri("//Alice", CRYPTO_ED25519)
    sr = Keypair.create_from_uri("//Alice", CRYPTO_SR25519)
    assert sp_core.rejects_legacy_public_keys(bytes(ed.public_key)) is False
    assert sp_core.rejects_legacy_public_keys(bytes(sr.public_key)) is False

    for fixed_ct in sp_core.FIXED_PQ_CRYPTO_TYPES:
        kp = Keypair.create_from_mnemonic(Keypair.generate_mnemonic(24), fixed_ct)
        assert sp_core.rejects_legacy_public_keys(bytes(kp.public_key)) is True

    with pytest.raises(ValueError, match="32 bytes"):
        sp_core.rejects_legacy_public_keys(b"\x00" * 31)


def test_new_rotating_wallets_always_generate_off_curve_accounts(tmp_path) -> None:
    from bittensor import sp_core
    from bittensor.wallet import Wallet

    for idx, ct in enumerate((*sp_core.HASHED_CRYPTO_TYPES, *sp_core.FIXED_PQ_CRYPTO_TYPES)):
        wallet = Wallet(f"rot-{idx}", path=str(tmp_path))
        wallet.create_new_coldkey(use_password=False, overwrite=True, suppress=True, crypto_type=ct)
        wallet.create_new_hotkey(use_password=False, overwrite=True, suppress=True, crypto_type=ct)
        assert sp_core.rejects_legacy_public_keys(bytes(wallet.coldkeypub.public_key)) is True
        assert sp_core.rejects_legacy_public_keys(bytes(wallet.hotkeypub.public_key)) is True

    # Opt-in off_curve=False samples an on-curve account for rotating AND fixed PQ types.
    on_curve_wallet = Wallet("rot-oncurve", path=str(tmp_path))
    on_curve_wallet.create_new_coldkey(
        use_password=False,
        overwrite=True,
        suppress=True,
        crypto_type=sp_core.CRYPTO_HASHED,
        off_curve=False,
    )
    assert sp_core.rejects_legacy_public_keys(bytes(on_curve_wallet.coldkeypub.public_key)) is False
    for idx, fixed_ct in enumerate(sp_core.FIXED_PQ_CRYPTO_TYPES):
        fixed_wallet = Wallet(f"fixed-oncurve-{idx}", path=str(tmp_path))
        fixed_wallet.create_new_coldkey(
            use_password=False,
            overwrite=True,
            suppress=True,
            crypto_type=fixed_ct,
            off_curve=False,
        )
        assert (
            sp_core.rejects_legacy_public_keys(bytes(fixed_wallet.coldkeypub.public_key)) is False
        )
        assert sp_core.requires_upfront_registration(fixed_wallet.coldkeypub) is True
        fixed_wallet.unlock_coldkey()
        assert fixed_wallet.coldkey.public_key == fixed_wallet.coldkeypub.public_key
        assert sp_core.requires_upfront_registration(fixed_wallet.coldkey) is True


def test_ecdsa_keypair_derivation_sign_verify_and_keyfile_roundtrip() -> None:
    from bittensor import sp_core

    alice = Keypair.create_from_uri("//Alice", sp_core.CRYPTO_ECDSA)
    assert alice.crypto_type == sp_core.CRYPTO_ECDSA
    assert alice.account_type == "standard"
    assert alice.signing_scheme == "ecdsa"
    compressed = bytes(alice.ecdsa_public_key)
    assert len(compressed) == 33
    assert bytes(alice.public_key) == sp_core.ecdsa_account_id(compressed)
    assert alice.ss58_address == sp_core.ecdsa_ss58_encode(compressed)

    pub_from_compressed = Keypair(public_key=compressed, crypto_type=sp_core.CRYPTO_ECDSA)
    assert pub_from_compressed.ss58_address == alice.ss58_address

    mnemonic = Keypair.generate_mnemonic(12)
    full = Keypair.create_from_mnemonic(mnemonic, sp_core.CRYPTO_ECDSA)
    msg = b"ecdsa payload message"
    sig = bytes(full.sign(msg))
    assert len(sig) == 65
    assert full.verify(msg, sig) is True
    assert pub_from_compressed.verify(msg, sig) is False
    assert sp_core.verify_strict(msg, sig, full.ss58_address, sp_core.CRYPTO_ECDSA) is True
    assert sp_core.verify_strict(b"other", sig, full.ss58_address, sp_core.CRYPTO_ECDSA) is False

    wrapped_sig = bytes(full.sign(b"<Bytes>" + msg + b"</Bytes>"))
    assert full.verify(msg, wrapped_sig) is True
    assert sp_core.verify_strict(msg, wrapped_sig, full.ss58_address, sp_core.CRYPTO_ECDSA) is False

    raw = sp_core.serialized_keypair_to_keyfile_data(full)
    restored = sp_core.deserialize_keypair_from_keyfile_data(raw)
    assert restored.crypto_type == sp_core.CRYPTO_ECDSA
    assert restored.ss58_address == full.ss58_address
    assert restored.verify(msg, sig) is True

    assert sp_core.account_crypto_type(sp_core.CRYPTO_ECDSA, None) == sp_core.CRYPTO_ECDSA
    assert sp_core.account_crypto_type(sp_core.CRYPTO_ECDSA, "standard") == sp_core.CRYPTO_ECDSA
    with pytest.raises(ValueError, match="standard"):
        sp_core.account_crypto_type(sp_core.CRYPTO_ECDSA, "hashed")
