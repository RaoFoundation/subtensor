"""PQ wallet keys fail closed for arbitrary messages and HTTP authentication."""

import pytest

from bittensor import http_auth, wallets
from bittensor.sp_core import (
    CRYPTO_ED25519,
    CRYPTO_HASHED,
    CRYPTO_HASHED_ED25519,
    CRYPTO_SR25519,
    Keypair,
)


@pytest.fixture(params=[7, 8, 9, 10, 11, 12])
def key(request):
    return Keypair.create_from_seed(bytes([82]) * 32, request.param)


def test_pq_message_signing_is_unsupported(key):
    with pytest.raises(ValueError, match="post-quantum arbitrary message signing is not supported"):
        wallets.sign_message_key("hello", key)


def test_pq_http_signing_is_unsupported(key):
    with pytest.raises(ValueError, match="post-quantum HTTP signing is not supported"):
        http_auth.sign(key, method="POST", path="/infer", body=b"request")


async def test_pq_http_signer_preparation_is_unsupported(key):
    with pytest.raises(ValueError, match="post-quantum HTTP signing is not supported"):
        await http_auth.prepare_signer(key, client=None)


def test_pq_http_verification_is_unsupported(key):
    with pytest.raises(ValueError, match="post-quantum HTTP authentication is not supported"):
        http_auth.verify(
            {},
            b"request",
            method="POST",
            path="/infer",
            self_hotkey_ss58=key.ss58_address,
            expected_crypto_type=key.crypto_type,
        )


def test_pq_message_verification_does_not_accept_transaction_proofs(key):
    proof = bytes(key.sign_mldsa(b"hello"))
    with pytest.raises(ValueError, match="post-quantum message verification is not supported"):
        wallets.verify_message("hello", proof.hex(), key.ss58_address, key.crypto_type)


@pytest.mark.parametrize("crypto_type", [7, 10, 12])
def test_pq_receiving_address_message_verification_is_unsupported(crypto_type):
    from bittensor.receiving import receiving_address

    key = Keypair.create_from_seed(bytes([82]) * 32, crypto_type)
    proof = bytes(key.sign_mldsa(b"hello"))
    with pytest.raises(ValueError, match="post-quantum message verification is not supported"):
        wallets.verify_message("hello", proof.hex(), receiving_address(key))


@pytest.mark.parametrize("crypto_type", [7, 10, 12])
@pytest.mark.parametrize("bad_signature", ["not-hex", "0x123"])
def test_pq_receiving_address_malformed_hex_still_raises_unsupported(crypto_type, bad_signature):
    from bittensor.receiving import receiving_address

    key = Keypair.create_from_seed(bytes([82]) * 32, crypto_type)
    with pytest.raises(ValueError, match="post-quantum message verification is not supported"):
        wallets.verify_message("hello", bad_signature, receiving_address(key))


@pytest.mark.parametrize("pq_crypto_type", [7, 10, 12])
@pytest.mark.parametrize(
    "trusted_classical",
    [CRYPTO_ED25519, CRYPTO_SR25519, CRYPTO_HASHED, CRYPTO_HASHED_ED25519],
)
def test_pq_receiving_address_returns_false_for_trusted_classical_crypto_type(
    pq_crypto_type, trusted_classical
):
    from bittensor.receiving import receiving_address

    key = Keypair.create_from_seed(bytes([82]) * 32, pq_crypto_type)
    proof = bytes(key.sign_mldsa(b"hello"))
    address = receiving_address(key)
    assert wallets.verify_message("hello", proof.hex(), address, trusted_classical) is False
    assert wallets.verify_message("hello", "not-hex", address, trusted_classical) is False


@pytest.mark.parametrize("bad_signature", ["not-hex", "0x123"])
def test_cli_pq_receiving_address_malformed_signature_is_unsupported(bad_signature):
    from typer.testing import CliRunner

    from bittensor.cli.main import app
    from bittensor.receiving import receiving_address

    key = Keypair.create_from_seed(bytes([82]) * 32, 7)
    result = CliRunner().invoke(
        app,
        [
            "--json",
            "wallet",
            "verify",
            "--message",
            "hello",
            "--signature",
            bad_signature,
            "--ss58",
            receiving_address(key),
        ],
    )
    assert result.exit_code == 1, result.output
    assert "post-quantum message verification is not supported" in result.output


def test_cli_pq_message_verification_is_unsupported():
    from typer.testing import CliRunner

    from bittensor.cli.main import app

    key = Keypair.create_from_seed(bytes([82]) * 32, 9)
    result = CliRunner().invoke(
        app,
        [
            "--json",
            "wallet",
            "verify",
            "--message",
            "hello",
            "--signature",
            bytes(key.sign_mldsa(b"hello")).hex(),
            "--ss58",
            key.ss58_address,
            "--crypto-type",
            "falcon512",
        ],
    )
    assert result.exit_code == 1, result.output
    assert "post-quantum message verification is not supported" in result.output


def test_cli_pq_message_signing_fails_without_querying_chain(key, tmp_path, monkeypatch):
    from typer.testing import CliRunner

    from bittensor.cli.context import AppContext
    from bittensor.cli.main import app
    from bittensor.wallet import Wallet

    wallet = Wallet("pq", path=str(tmp_path))
    wallet.coldkey_file.set_keypair(key, encrypt=False)
    wallet.coldkeypub_file.set_keypair(key.public_only(), encrypt=False)
    monkeypatch.setattr(AppContext, "run", lambda *_: pytest.fail("must not query the chain"))
    result = CliRunner().invoke(
        app,
        [
            "--yes",
            "--json",
            "--wallet-path",
            str(tmp_path),
            "--wallet",
            "pq",
            "wallet",
            "sign",
            "--message",
            "hello",
        ],
    )
    assert result.exit_code == 1, result.output
    assert "post-quantum arbitrary message signing is not supported" in result.output
    assert "btcli tx remark" in result.output
