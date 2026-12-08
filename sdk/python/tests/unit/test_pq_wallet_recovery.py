"""Wallet recovery and submission checks for PQ migrations."""

import asyncio
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import bittensor_core
import pytest

from bittensor import pq_migration, seed_migration
from bittensor.cli.commands.evm import pq as evm
from bittensor.sp_core import Keypair, ss58_encode
from bittensor.wallet import Wallet

MNEMONIC = "bottom drive obey lake curtain smoke basket hold race lonely fit walk"


# A passphrased wallet must recover the SLH key controlling its existing migrated funds.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_passphrased_base_mnemonic_restores_both_slh_derivations(tmp_path, monkeypatch):
    passphrase = "test passphrase"
    mini = bytes(bittensor_core.mini_secret_from_mnemonic(MNEMONIC, passphrase))
    account = bytes(bittensor_core.derive_substrate_suri_address(MNEMONIC, passphrase, "", 0))
    canonical = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(mini)
    legacy_seed = bytes(bittensor_core.derive_substrate_suri_pq_seed(MNEMONIC, passphrase, "", 0))
    old_key = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(legacy_seed)
    assert old_key.public_key != canonical.public_key

    monkeypatch.setattr(
        seed_migration, "read_mnemonic_and_passphrase", lambda **kw: (MNEMONIC, passphrase)
    )
    monkeypatch.setattr(bittensor_core, "prove_mnemonic_migration", lambda *args: b"proof")
    for name, expected, requested in [
        ("canonical", canonical, None),
        ("restored", old_key, bytes(old_key.public_key)),
    ]:
        ctx = SimpleNamespace(
            wallet_path=str(tmp_path / "wallets"),
            dry_run=False,
            output=Mock(),
            confirm=Mock(),
            run=Mock(side_effect=AssertionError),
        )
        seed_migration.migrate_seed(
            ctx,
            kind="mini-secret",
            use_mnemonic=True,
            address=ss58_encode(account),
            mnemonic_stdin=True,
            derivation_path="",
            pq_wallet_name=name,
            genesis_hash="0x" + "55" * 32,
            proof_out=tmp_path / (name + ".json"),
            migration_type="slh-dsa-shake-128s",
            recovery_slh_public=requested,
            unlock_options={"password": "test-password"},
        )
        restored = Wallet(name, path=ctx.wallet_path)
        signer = pq_migration.unlock_pq_signer(restored, password="test-password")
        assert bytes(signer.public_key) == bytes(expected.public_key)
        assert (
            pq_migration.substrate_base_migration_key(
                mini, "slh-dsa-shake-128s", requested
            ).public_key
            == expected.public_key
        )
        assert len(signer.sign(b"transfer signed with the restored key")) == 32 + 7856


# A mismatched EIP-191 backup must never bind funds to a key the saved wallet cannot use.
# PROTECTED_REGRESSION: changes require explicit human approval.
@pytest.mark.parametrize("scheme", ["ml-dsa-65", "p384-rolling"])
def test_existing_eip191_wallet_authenticates_its_encrypted_key_before_binding(tmp_path, scheme):
    h160 = bytes([3]) * 20
    mapped = bytes(bittensor_core.evm_mapped_account(h160))
    wallet = Wallet("bound", path=str(tmp_path))
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([4]) * 32)
    pq_migration.save_wallet(
        key,
        SimpleNamespace(coldkeypub=Keypair(ss58_address=ss58_encode(mapped))),
        wallet,
        "test-password",
        pq_key_type=scheme,
        extra_public_metadata={"h160": "0x" + h160.hex()},
    )
    args = dict(h160_hex="0x" + h160.hex(), migration_type=scheme, password="test-password")
    verified, _ = evm._read_saved_evm_pq_commitment(wallet, **args)
    path = Path(wallet.coldkeypub_file.path)
    original = path.read_bytes()
    edited = json.loads(original)
    if scheme == "p384-rolling":
        edited["pqInitialCommitment"] = "0x" + "ff" * 32
    else:
        edited["pqPublicKey"] = "0x" + "ff" * 1952
    path.write_text(json.dumps(edited))
    with pytest.raises(ValueError, match="does not match the encrypted"):
        evm._read_saved_evm_pq_commitment(wallet, **args)
    path.write_bytes(original)
    assert evm._read_saved_evm_pq_commitment(wallet, **args)[0] == verified


async def test_explicit_shield_routes_evm_spend_through_encrypted_submission(monkeypatch):
    client = SimpleNamespace(
        submit_call=AsyncMock(
            return_value=SimpleNamespace(
                success=True,
                events=[{"module_id": "EVM", "event_id": "Executed"}],
                block_hash="0x00",
                extrinsic_hash="0x01",
            )
        ),
        _substrate=SimpleNamespace(
            raw=SimpleNamespace(
                compose_call=AsyncMock(return_value="call"), clear_nonce_cache_for_account=Mock()
            )
        ),
    )
    signer = SimpleNamespace(ss58_address="mapped")
    monkeypatch.setattr(
        evm, "_authorized_wallet", AsyncMock(return_value=(signer, bytes(32), "0x" + "11" * 20))
    )
    await evm._pq_evm_call(
        client,
        SimpleNamespace(mev_shield=True),
        "pq",
        bytes(20),
        b"data",
        0,
        100_000,
        1,
        False,
        _reviewed=True,
    )
    client.submit_call.assert_awaited_once_with(
        "call",
        signer,
        shielded=True,
        wait_for_inclusion=True,
        wait_for_finalization=True,
    )


@pytest.mark.parametrize("kind,one_sided", [("mini-secret", False), ("evm", False), ("evm", True)])
def test_offline_mldsa_package_recognizes_and_repairs_revealed_bindings(tmp_path, kind, one_sided):
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([6]) * 32)
    public = bytes(key.public_key)
    record = {"scheme": "MlDsa65", "public": "0x" + public.hex()}
    target = ss58_encode(bytes(32)) if kind == "mini-secret" else "0x" + "11" * 20
    genesis = "0x" + "88" * 32
    proof = tmp_path / "proof.json"
    proof.write_text(
        json.dumps(
            {
                "version": 1,
                "kind": kind,
                "address": target,
                "scheme": "ml-dsa-65",
                "genesis_hash": genesis,
                "proof": "0x01",
                "commitment": {"alg": "MlDsa65", "hash": "0x" + pq_migration.commitment(public)},
            }
        )
    )

    async def query(pallet, item, args, block_hash=None):
        if item == "PqKeyOf" and (not one_sided or block_hash == "finalized"):
            return record
        if item == "PqKeyOfH160":
            return record
        return None

    raw = SimpleNamespace(
        query=query,
        genesis_hash=AsyncMock(return_value=genesis),
        compose_call=AsyncMock(return_value=SimpleNamespace(data=b"call")),
        submit_extrinsic=AsyncMock(
            return_value=SimpleNamespace(
                is_success=True, block_hash="finalized", total_fee_amount=0
            )
        ),
    )
    ctx = SimpleNamespace(
        dry_run=False,
        output=Mock(),
        run=lambda callback: asyncio.run(
            callback(SimpleNamespace(_substrate=SimpleNamespace(raw=raw)))
        ),
    )
    seed_migration.submit_proof_package(ctx, proof_path=proof)
    if one_sided:
        assert raw.compose_call.await_args.args == (
            "PqKeys",
            "migrate_h160_with_proof",
            {"address": target, "scheme": "MlDsa65", "pq_public": public, "proof": b"\x01"},
        )
    else:
        raw.submit_extrinsic.assert_not_awaited()
        assert ctx.output.detail.call_args.args[1]["already_bound"] is True


def test_mini_secret_decrypts_with_supplied_wallet_password(tmp_path, monkeypatch):
    wallet = Wallet("source", path=str(tmp_path))
    wallet.regenerate_coldkey(
        seed=bytes([9]) * 32, use_password=True, suppress=True, coldkey_password="test-password"
    )
    unlocked = wallet.get_coldkey("test-password")
    monkeypatch.setattr("bittensor.keyfiles._prompt_password", Mock(side_effect=AssertionError))
    assert pq_migration.mini_secret(wallet, unlocked, password="test-password") == bytes([9]) * 32


def test_frozen_rolling_h160_status_reports_recovery_before_spending():
    h160 = "0x" + "42" * 20
    mapped = ss58_encode(bytes(bittensor_core.evm_mapped_account(bytes.fromhex(h160[2:]))))
    committed = {"alg": "P384Rolling", "hash": "0x" + "ac" * 32}
    ctx = SimpleNamespace(
        output=Mock(),
        run=lambda callback: (None, committed, None, committed, mapped, h160, True),
    )
    seed_migration.h160_status(ctx, h160)
    fields = ctx.output.detail.call_args.args[1]
    assert fields["evm_enforcement"] is True
    assert fields["pq_evm_call_available"] is False
    assert "seed proof" in fields["note"]


def test_rolling_wallet_status_matches_transition_to_mldsa(tmp_path, monkeypatch):
    from bittensor.cli.commands import wallet as commands

    wallet = Wallet("rolling", path=str(tmp_path))
    source = Wallet("source", path=str(tmp_path))
    source.regenerate_coldkey(seed=bytes([8]) * 32, use_password=False, suppress=True)
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([8]) * 32)
    pq_migration.save_wallet(key, source, wallet, "test-password", pq_key_type="p384-rolling")
    address = source.coldkeypub.ss58_address
    expected = {"alg": "MlDsa65", "hash": "0x" + pq_migration.commitment(bytes(key.public_key))}
    password_file = tmp_path / "password"
    password_file.write_text("test-password")
    ctx = SimpleNamespace(
        wallet=lambda: wallet,
        resolve_address=lambda field, supplied: supplied,
        run=lambda callback: (None, expected, False),
        output=Mock(),
        wallet_password_file=str(password_file),
        macos_password=False,
        keychain_password=False,
    )
    cli_ctx = SimpleNamespace(obj=ctx)
    monkeypatch.setattr(commands, "ctx_of", lambda ctx: ctx.obj)
    commands.pq_status(cli_ctx, address=address)
    assert ctx.output.detail.call_args.args[1]["local_wallet_match"] is True
    pubfile = Path(wallet.coldkeypub_file.path)
    metadata = json.loads(pubfile.read_text())
    del metadata["pqTransitionCommitment"]
    pubfile.write_text(json.dumps(metadata))
    commands.pq_status(cli_ctx, address=address)
    assert ctx.output.detail.call_args.args[1]["local_wallet_match"] is None
    commands.pq_status(cli_ctx, address=address, resolve_rolling_index=True)
    assert ctx.output.detail.call_args.args[1]["local_wallet_match"] is True
