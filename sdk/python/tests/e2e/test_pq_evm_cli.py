"""PQ EVM CLI against a disposable Alice-root chain built from this checkout."""

from __future__ import annotations

import asyncio
import json
import os
import sys
from pathlib import Path
from urllib.parse import urlsplit

import bittensor_core
import pytest
from eth_account import Account
from eth_account.signers.local import LocalAccount

import bittensor as bt
from bittensor.evm.addresses import h160_to_ss58
from bittensor.evm.rpc import EvmRpc, EvmRpcError
from bittensor.pq_migration import PqMigrationSigner
from bittensor.sp_core import Keypair

ENDPOINT = os.getenv("E2E_WALLET_ENDPOINT")
pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not ENDPOINT, reason="requires a disposable Alice-root chain"),
]

# Public BIP39 test vector, never a user wallet or secret.
MNEMONIC = (
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
)
PASSWORD = "disposable-local-only"


def _evm_endpoint():
    endpoint = urlsplit(ENDPOINT)
    assert endpoint.hostname in {"127.0.0.1", "localhost", "::1"}
    return f"http://{endpoint.netloc}"


def _ec_transaction(private_key, rpc, to, value=0):
    """Test-only secp256k1 transaction; production PQ cryptography stays in Rust."""
    account = Account.from_key(private_key)
    return _ec_transaction_from(account, rpc, to, value)


def _ec_transaction_from(account: LocalAccount, rpc, to, value=0):
    transaction = {
        "chainId": rpc.chain_id(),
        "nonce": rpc.get_nonce(account.address),
        "to": to,
        "value": value,
        "gas": 21_000,
        "gasPrice": rpc.gas_price(),
    }
    return account.sign_transaction(transaction).raw_transaction


def _record(label, value):
    if location := os.getenv("E2E_EVIDENCE_DIR"):
        with (Path(location) / "pq-evm-e2e-output.txt").open("a") as output:
            output.write(f"{label}\n{json.dumps(value)}\n")


def _ec_rejected(rpc, raw, expected_code):
    try:
        rpc.send_raw_transaction(raw)
    except EvmRpcError as error:
        assert str(expected_code) in str(error), error
        _record(
            "$ eth_sendRawTransaction (expected refusal)",
            {"custom_code": expected_code, "error": str(error)},
        )
        return error
    raise AssertionError("ordinary ECDSA transaction unexpectedly entered the local pool")


def _ec_accepted(rpc, raw):
    tx_hash = rpc.send_raw_transaction(raw)
    receipt = rpc.wait_for_receipt(tx_hash)
    assert receipt["status"] == "0x1", receipt
    _record(
        "$ eth_sendRawTransaction",
        {"hash": tx_hash, "status": receipt["status"], "blockNumber": receipt["blockNumber"]},
    )


async def _cli(wallet_path, *args, stdin="", ok=True, poison_password=None):
    env = dict(os.environ)
    env["BT_WALLET_PASSWORD"] = PASSWORD if poison_password is None else poison_password
    for name in (
        "CONFIG",
        "ADDRESSES_PATH",
        "PROXIES_PATH",
        "MULTISIGS_PATH",
        "MULTISIG_CACHE",
        "SUBNET_NAMES_CACHE",
        "TOKEN_SYMBOLS_CACHE",
        "PROTECTED_PATH",
        "PROXY_ANNOUNCEMENTS_PATH",
    ):
        env[f"BTCLI_{name}"] = str(wallet_path / f"{name.lower()}.json")
    process = await asyncio.create_subprocess_exec(
        sys.executable,
        "-m",
        "bittensor.cli.main",
        "--yes",
        "--json",
        "--no-mev-shield",
        "--network",
        ENDPOINT,
        "--fallback-endpoints",
        "none",
        "--archive-endpoints",
        "none",
        "--wallet-path",
        str(wallet_path / "wallets"),
        *args,
        env=env,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    stdout, stderr = await asyncio.wait_for(process.communicate(stdin.encode()), 180)
    transcript = (
        f"$ btcli {' '.join(args)}\n"
        f"secret input: stdin (redacted)\n"
        f"{stdout.decode()}{stderr.decode()}"
    )
    if location := os.getenv("E2E_EVIDENCE_DIR"):
        with (Path(location) / "pq-evm-e2e-output.txt").open("a") as output:
            output.write(transcript)
    if ok and process.returncode:
        raise AssertionError(stdout.decode() + stderr.decode())
    decoder, values, remaining = json.JSONDecoder(), [], stdout.decode().strip()
    while remaining:
        value, end = decoder.raw_decode(remaining)
        values.append(value)
        remaining = remaining[end:].strip()
    return values[-1] if values else None


async def test_pq_evm_bind_transfer_call_and_pq_sudo_freeze(tmp_path):
    alice = bt.Wallet("alice", path=str(tmp_path / "wallets"))
    alice._set_coldkey(
        Keypair.create_from_uri("//Alice"),
        encrypt=False,
        overwrite=True,
        save_coldkey_to_env=False,
        coldkey_password=None,
    )
    setup = await _cli(tmp_path, "--wallet", "alice", "evm", "setup-localnet")
    assert setup
    migrated = await _cli(
        tmp_path,
        "--wallet",
        "alice",
        "wallet",
        "migrate",
        "--generate-pq",
        "--pq-wallet-name",
        "alice-pq",
        "--no-prompt",
    )
    assert migrated["bound"] is True

    rpc = EvmRpc(_evm_endpoint())
    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        genesis = bytes.fromhex((await client._substrate.raw.genesis_hash()).removeprefix("0x"))
        derived = bittensor_core.evm_bind_from_mnemonic(MNEMONIC, genesis)
        mapped = h160_to_ss58("0x" + derived["h160"].hex())
        ec_account = Account.from_key(bytes([0x19]) * 32)
        ec_mapped = h160_to_ss58(ec_account.address)
        funding_signer = PqMigrationSigner(
            bt.Wallet("alice-pq", path=str(tmp_path / "wallets")), password=PASSWORD
        )
        for recipient in (mapped, ec_mapped):
            result = await client.execute(
                bt.intents.Transfer(recipient, 20), funding_signer, shielded=False
            )
            assert result.success, result.to_dict()

    _record(
        "$ eth_getBalance",
        {
            "address": ec_account.address,
            "mapped_account": ec_mapped,
            "balance_wei": rpc.get_balance_wei(ec_account.address),
            "gas_price_wei": rpc.gas_price(),
        },
    )
    unbound_raw = _ec_transaction(ec_account.key, rpc, "0x" + "42" * 20)
    _ec_accepted(rpc, unbound_raw)
    bound = await _cli(
        tmp_path,
        "evm",
        "bind",
        "--pq-wallet.name",
        "pq_evm",
        "--mnemonic-stdin",
        "--pq-wallet-password-stdin",
        stdin=f"{MNEMONIC}\n{PASSWORD}\n{PASSWORD}\n",
        poison_password="must-not-be-read",
    )
    assert bound["verified"] is True
    status = await _cli(tmp_path, "evm", "pq-status", "--address", bound["address"])
    assert status["binding"]["pq_key"] == status["mirrored"]["pq_key"]

    Account.enable_unaudited_hdwallet_features()
    bound_account = Account.from_mnemonic(MNEMONIC, account_path="m/44'/60'/0'/0/0")
    assert bound_account.address.lower() == "0x" + derived["h160"].hex()
    ethereum = _ec_transaction_from(bound_account, rpc, "0x" + "42" * 20)
    _ec_rejected(rpc, ethereum, 220)

    transferred = await _cli(
        tmp_path,
        "evm",
        "transfer",
        "--pq-wallet.name",
        "pq_evm",
        "--dest",
        "0x" + "43" * 20,
        "--amount",
        "1",
        "--pq-wallet-password-stdin",
        poison_password="must-not-be-read",
        stdin=PASSWORD + "\n",
    )
    # The canonical backing received the complete value. Its EVM view has
    # dust from the existing runner's gas-conversion accounting.
    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        target = h160_to_ss58("0x" + "43" * 20)
        account = await client.query(bt.storage.System.Account, [target])
        assert int(account["data"]["free"]) == 10**9
        h160_balance = rpc.get_balance_wei("0x" + "43" * 20)
        _record(
            "$ eth_getBalance (PQ H160 transfer; existing conversion dust)",
            {"balance_wei": h160_balance, "native_free_rao": int(account["data"]["free"])},
        )

    destination = Keypair.create_from_uri("//Eve").ss58_address
    async with bt.Client(ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        before = int((await client.query(bt.storage.System.Account, [destination]))["data"]["free"])
        transferred = await _cli(
            tmp_path,
            "evm",
            "transfer",
            "--pq-wallet.name",
            "pq_evm",
            "--dest",
            destination,
            "--amount",
            "1",
            "--pq-wallet-password-stdin",
            poison_password="must-not-be-read",
            stdin=PASSWORD + "\n",
        )
        assert transferred["success"] is True
        after = int((await client.query(bt.storage.System.Account, [destination]))["data"]["free"])
        assert after - before == 1_000_000_000

        called = await _cli(
            tmp_path,
            "evm",
            "call",
            "--pq-wallet.name",
            "pq_evm",
            "--target",
            "0x0000000000000000000000000000000000000042",
            "--data",
            "0x",
            "--value",
            "1",
            "--pq-wallet-password-stdin",
            poison_password="must-not-be-read",
            stdin=PASSWORD + "\n",
        )
        assert called["success"] is True

        try:
            for frozen in (True, False):
                result = await _cli(
                    tmp_path,
                    "--wallet",
                    "alice-pq",
                    "wallet",
                    "set-ec-frozen",
                    "--frozen",
                    str(frozen).lower(),
                )
                assert result["ec_frozen"] is frozen
                assert result["block_hash"]
                assert await client.query(bt.storage.PqKeys.EcFrozen) is frozen
                if frozen:
                    _ec_rejected(
                        rpc, _ec_transaction(ec_account.key, rpc, "0x" + "42" * 20, value=1), 221
                    )
                    _ec_rejected(rpc, ethereum, 220)
                    transferred = await _cli(
                        tmp_path,
                        "evm",
                        "transfer",
                        "--pq-wallet.name",
                        "pq_evm",
                        "--dest",
                        "0x" + "43" * 20,
                        "--amount",
                        "1",
                        "--pq-wallet-password-stdin",
                        poison_password="must-not-be-read",
                        stdin=PASSWORD + "\n",
                    )
                    assert transferred["success"] is True
                else:
                    _ec_accepted(rpc, _ec_transaction(ec_account.key, rpc, "0x" + "42" * 20))
        finally:
            if await client.query(bt.storage.PqKeys.EcFrozen):
                result = await _cli(
                    tmp_path,
                    "--wallet",
                    "alice-pq",
                    "wallet",
                    "set-ec-frozen",
                    "--frozen",
                    "false",
                )
                assert result["ec_frozen"] is False
                assert result["block_hash"]
