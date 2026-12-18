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
def test_passphrased_base_mnemonic_restores_both_slh_derivations(tmp_path):
    passphrase = "test passphrase"
    mini = bytes(bittensor_core.mini_secret_from_mnemonic(MNEMONIC, passphrase))
    account = bytes(bittensor_core.derive_substrate_suri_address(MNEMONIC, passphrase, "", 0))
    canonical = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(mini)
    legacy_seed = bytes(bittensor_core.derive_substrate_suri_pq_seed(MNEMONIC, passphrase, "", 0))
    old_key = bittensor_core.SlhPqMigrationKeypair.from_mini_secret(legacy_seed)
    assert old_key.public_key != canonical.public_key

    linked = SimpleNamespace(coldkeypub=Keypair(ss58_address=ss58_encode(account)))
    for name, expected, requested in [
        ("canonical", canonical, None),
        ("restored", old_key, bytes(old_key.public_key)),
    ]:
        derived = pq_migration.substrate_base_migration_key(mini, "slh-dsa-shake-128s", requested)
        assert bytes(derived.public_key) == bytes(expected.public_key)
        dest = Wallet(name, path=str(tmp_path / "wallets"))
        pq_migration.save_wallet(
            derived, linked, dest, "test-password", pq_key_type="slh-dsa-shake-128s"
        )
        restored = Wallet(name, path=str(tmp_path / "wallets"))
        signer = pq_migration.unlock_pq_signer(restored, password="test-password")
        assert bytes(signer.public_key) == bytes(expected.public_key)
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
            "migrate_h160_with_commitment",
            {
                "address": target,
                "commitment": {
                    "alg": "MlDsa65",
                    "hash": bytes.fromhex(pq_migration.commitment(public)),
                },
                "proof": b"\x01",
            },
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


def test_verify_hashed_authorization_supports_in_place_migrated_account():
    from bittensor import sp_core, wallets

    permanent = bytes([0x33]) * 32
    payload = b"in-place-migrated-rotating-payload"
    for crypto_type in (wallets.CRYPTO_HASHED, wallets.CRYPTO_HASHED_ED25519):
        kp = wallets.Keypair.from_migrated_seed(bytes([0x12]) * 32, permanent, crypto_type)
        descriptor = bytes(kp.hashed_descriptor)
        commitment = bytes(kp.hashed_commitment(0))
        proof = bytes(kp.sign_hashed(payload))

        assert (
            sp_core.verify_hashed_authorization(proof, payload, descriptor, 0, commitment) is False
        )
        assert (
            sp_core.verify_hashed_authorization(
                proof, payload, descriptor, 0, commitment, account=permanent
            )
            is True
        )
        assert (
            sp_core.verify_hashed_authorization(
                proof, payload, descriptor, 0, commitment, account=bytes([0x44]) * 32
            )
            is False
        )


def test_equivalent_suri_spellings_derive_identical_migration_seeds():
    for lhs, rhs, scheme in (("//1", "//01", 0), ("//1", "//01", 1), ("/0", "/00", 0)):
        assert bytes(
            bittensor_core.derive_substrate_suri_pq_seed(MNEMONIC, None, lhs, scheme)
        ) == bytes(bittensor_core.derive_substrate_suri_pq_seed(MNEMONIC, None, rhs, scheme))
        assert bytes(
            bittensor_core.derive_substrate_suri_hashed_v1_seed(MNEMONIC, None, lhs, scheme)
        ) == bytes(bittensor_core.derive_substrate_suri_hashed_v1_seed(MNEMONIC, None, rhs, scheme))


def test_wallet_save_rolls_back_both_files_when_durability_fails_after_replace(
    tmp_path, monkeypatch
):
    from bittensor import wallets
    from bittensor.keyfiles import Keyfile

    # 1. save_migrated_rotating_wallet: overwrite fails on durability AFTER replacing public file.
    dest_rot = Wallet("rot_atomic", path=str(tmp_path))
    kp1 = wallets.Keypair.from_migrated_seed(
        bytes([1]) * 32, bytes([0xAA]) * 32, wallets.CRYPTO_HASHED
    )
    kp2 = wallets.Keypair.from_migrated_seed(
        bytes([2]) * 32, bytes([0xAA]) * 32, wallets.CRYPTO_HASHED
    )
    pq_migration.save_migrated_rotating_wallet(kp1, dest_rot, "pw1")
    secret_path = Path(dest_rot.coldkey_file.path)
    pub_path = Path(dest_rot.coldkeypub_file.path)
    orig_secret = secret_path.read_bytes()
    orig_pub = pub_path.read_bytes()

    real_write = Keyfile._write_data

    def fail_after_first_replace(self, data, overwrite=False):
        real_write(self, data, overwrite=overwrite)
        raise OSError("simulated fsync failure after first replace")

    monkeypatch.setattr(Keyfile, "_write_data", fail_after_first_replace)
    with pytest.raises(OSError, match="simulated fsync failure after first replace"):
        pq_migration.save_migrated_rotating_wallet(kp2, dest_rot, "pw2", overwrite=True)
    assert secret_path.read_bytes() == orig_secret
    assert pub_path.read_bytes() == orig_pub

    calls = {"count": 0}

    def fail_after_second_replace(self, data, overwrite=False):
        calls["count"] += 1
        real_write(self, data, overwrite=overwrite)
        if calls["count"] >= 2:
            raise OSError("simulated fsync failure after replace")

    monkeypatch.setattr(Keyfile, "_write_data", fail_after_second_replace)
    with pytest.raises(OSError, match="simulated fsync failure"):
        pq_migration.save_migrated_rotating_wallet(kp2, dest_rot, "pw2", overwrite=True)
    assert secret_path.read_bytes() == orig_secret
    assert pub_path.read_bytes() == orig_pub

    # 2. save_wallet: fresh write fails on durability AFTER replacing the secret file (final write).
    monkeypatch.setattr(Keyfile, "_write_data", real_write)
    source = Wallet("src_pq", path=str(tmp_path))
    source.regenerate_coldkey(seed=bytes([5]) * 32, use_password=False, suppress=True)
    dest_pq = Wallet("pq_atomic", path=str(tmp_path))
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(bytes([5]) * 32)
    pq_pub = Path(dest_pq.coldkeypub_file.path)
    pq_sec = Path(dest_pq.coldkey_file.path)

    def fail_on_public_metadata_write(self, data, overwrite=False):
        real_write(self, data, overwrite=overwrite)
        if Path(self.path) == pq_pub and b"pqPublicKey" in data:
            raise OSError("simulated durability failure on public metadata")

    monkeypatch.setattr(Keyfile, "_write_data", fail_on_public_metadata_write)
    with pytest.raises(OSError, match="simulated durability failure"):
        pq_migration.save_wallet(key, source, dest_pq, "pw")
    assert not pq_pub.exists()
    assert not pq_sec.exists()


def test_seed_migration_rejects_overlong_suri_path_before_creating_wallet(tmp_path):
    import typer

    overlong = "//0" * 17
    with pytest.raises(ValueError, match="16-junction limit"):
        seed_migration._validate_substrate_suri_path(overlong)
    seed_migration._validate_substrate_suri_path("//0" * 16)

    account = bytes(bittensor_core.derive_substrate_suri_address(MNEMONIC, None, "", 0))
    ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        output=Mock(),
        run=Mock(side_effect=AssertionError("must reject before RPC or proving")),
        confirm=Mock(side_effect=AssertionError("must reject before confirmation")),
    )
    for migration_type in ("ml-dsa-65", "hashed-sr25519"):
        with pytest.raises(typer.Exit) as exc:
            seed_migration.migrate_seed(
                ctx,
                kind="mini-secret",
                address=ss58_encode(account),
                pq_wallet_name="should_not_exist",
                derivation_path=overlong,
                migration_type=migration_type,
                mnemonic_stdin=True,
                use_mnemonic=True,
            )
        assert exc.value.exit_code == 1
        assert not (tmp_path / "should_not_exist").exists()


# Concurrent wallet saves must never allow a losing writer to unlink the successful writer's
# encrypted signing key.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_concurrent_wallet_saves_never_delete_winners_secret_key(tmp_path, monkeypatch):
    import threading

    from bittensor import wallets
    from bittensor.keyfiles import Keyfile

    # 1. Two concurrent threads racing on an empty destination: exactly one succeeds,
    #    one raises FileExistsError, and BOTH encrypted secret + public files remain intact.
    dest = Wallet("race_wallet", path=str(tmp_path))
    kp1 = wallets.Keypair.from_migrated_seed(
        bytes([11]) * 32, bytes([0xCC]) * 32, wallets.CRYPTO_HASHED
    )
    kp2 = wallets.Keypair.from_migrated_seed(
        bytes([22]) * 32, bytes([0xCC]) * 32, wallets.CRYPTO_HASHED
    )
    barrier = threading.Barrier(2)
    outcomes: list[str] = []

    def worker(kp, pw):
        barrier.wait()
        try:
            pq_migration.save_migrated_rotating_wallet(kp, dest, pw, overwrite=False)
            outcomes.append(pw)
        except FileExistsError:
            outcomes.append("exists")

    t1 = threading.Thread(target=worker, args=(kp1, "pw1"))
    t2 = threading.Thread(target=worker, args=(kp2, "pw2"))
    t1.start()
    t2.start()
    t1.join()
    t2.join()
    assert outcomes.count("exists") == 1
    winner_pw = next(o for o in outcomes if o != "exists")
    secret_path = Path(dest.coldkey_file.path)
    pub_path = Path(dest.coldkeypub_file.path)
    assert secret_path.is_file()
    assert pub_path.is_file()
    unlocked = dest.get_coldkey(password=winner_pw)
    assert unlocked.ss58_address == kp1.ss58_address

    # 2. Even if an external unlocked writer creates secret_path right before
    #    _write_data(..., overwrite=False), FileExistsError must NOT unlink it.
    dest2 = Wallet("external_race", path=str(tmp_path))
    secret_path2 = Path(dest2.coldkey_file.path)
    real_write = Keyfile._write_data

    def simulate_external_winner(self, data, overwrite=False):
        if Path(self.path) == secret_path2 and not overwrite:
            secret_path2.parent.mkdir(parents=True, exist_ok=True)
            secret_path2.write_bytes(b"winner-encrypted-secret")
            raise FileExistsError(str(secret_path2))
        return real_write(self, data, overwrite=overwrite)

    monkeypatch.setattr(Keyfile, "_write_data", simulate_external_winner)
    with pytest.raises(FileExistsError):
        pq_migration.save_migrated_rotating_wallet(kp1, dest2, "pw1", overwrite=False)
    assert secret_path2.read_bytes() == b"winner-encrypted-secret"


# Migrated encrypted rotating hotkeys must unlock unattended through WalletSigner with an
# explicit password or password_file without triggering an interactive prompt.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_encrypted_migrated_rotating_hotkey_signs_unattended_via_wallet_signer(
    tmp_path, monkeypatch
):
    import getpass

    from bittensor import signing, wallets

    monkeypatch.setattr(
        getpass, "getpass", lambda *a, **kw: (_ for _ in ()).throw(AssertionError("prompted"))
    )
    wallet = Wallet("validator_hk", hotkey="miner_hk", path=str(tmp_path))
    permanent = bytes([0x55]) * 32
    kp = wallets.Keypair.from_migrated_seed(bytes([0x66]) * 32, permanent, wallets.CRYPTO_HASHED)
    pq_migration.save_migrated_rotating_wallet(kp, wallet, "hotkey-secret", role="hotkey")
    assert wallet.hotkey_file.is_encrypted()

    # 1. Explicit password unlocks and signs without prompting.
    signer = signing.WalletSigner(wallet, "hotkey", password="hotkey-secret")
    gen0 = signer.at_generation(0)
    assert gen0.ss58_address == kp.ss58_address
    assert len(gen0.sign_hashed(b"unattended-hotkey-tx")) > 0
    assert len(signer.at_generation(1).sign(b"unattended-hotkey-msg")) > 0

    # 2. Password file unlocks and signs without prompting.
    pw_file = tmp_path / "hk.pw"
    pw_file.write_text("hotkey-secret\n")
    signer2 = signing.WalletSigner(wallet, "hotkey", password_file=str(pw_file))
    assert signer2.at_generation(0).ss58_address == kp.ss58_address

    # 3. Wrong password fails cleanly with ValueError instead of prompting.
    signer_bad = signing.WalletSigner(wallet, "hotkey", password="wrong")
    with pytest.raises(ValueError, match="wrong password"):
        signer_bad.at_generation(0)


def test_resolve_h160_mapped_account_uses_finalized_head_and_propagates_errors():
    import asyncio

    h160 = "0x" + "ab" * 20
    alias_account = ss58_encode(bytes([0x77]) * 32)
    seen: list[tuple[str, str, list[str], str | None]] = []

    class FinalizedSubstrate:
        async def get_chain_finalised_head(self):
            return "0x" + "11" * 32

        async def query(self, module, storage_fn, params, *, block_hash=None):
            seen.append((module, storage_fn, list(params), block_hash))
            return alias_account

    mapped, is_alias = asyncio.run(
        pq_migration.resolve_h160_mapped_account(FinalizedSubstrate(), h160)
    )
    assert mapped == alias_account
    assert is_alias is True
    assert seen == [("HashedAccounts", "EvmAliases", [h160], "0x" + "11" * 32)]

    class FailingSubstrate:
        async def get_chain_finalised_head(self):
            return "0x" + "22" * 32

        async def query(self, module, storage_fn, params, *, block_hash=None):
            raise ConnectionError("RPC unavailable")

    with pytest.raises(ConnectionError, match="RPC unavailable"):
        asyncio.run(pq_migration.resolve_h160_mapped_account(FailingSubstrate(), h160))


def test_verify_hashed_authorization_preserves_legacy_five_arg_backend(monkeypatch):
    from bittensor import sp_core

    calls: list[tuple] = []

    def legacy_five_arg(proof, payload, descriptor, generation, expected_commitment):
        calls.append((proof, payload, descriptor, generation, expected_commitment))
        return True

    fake_backend = SimpleNamespace(verify_hashed_authorization=legacy_five_arg)
    monkeypatch.setattr(sp_core, "_backend", fake_backend)

    # Omitting account calls the 5-arg signature compatible with bittensor-core 0.1.17.
    assert sp_core.verify_hashed_authorization(b"p", b"m", b"d", 0, b"c") is True
    assert len(calls) == 1

    # Passing an explicit account against an older 5-arg backend raises a clear RuntimeError.
    with pytest.raises(RuntimeError, match="bittensor-core"):
        sp_core.verify_hashed_authorization(b"p", b"m", b"d", 0, b"c", account=bytes(32))


def test_rollback_isolates_secondary_errors_and_preserves_secret_permissions(tmp_path, monkeypatch):
    import stat

    from bittensor import wallets
    from bittensor.keyfiles import Keyfile

    dest = Wallet("rollback_mode", path=str(tmp_path))
    kp1 = wallets.Keypair.from_migrated_seed(
        bytes([1]) * 32, bytes([0xDD]) * 32, wallets.CRYPTO_HASHED
    )
    kp2 = wallets.Keypair.from_migrated_seed(
        bytes([2]) * 32, bytes([0xDD]) * 32, wallets.CRYPTO_HASHED
    )
    pq_migration.save_migrated_rotating_wallet(kp1, dest, "pw1")
    secret_path = Path(dest.coldkey_file.path)
    pub_path = Path(dest.coldkeypub_file.path)
    orig_secret = secret_path.read_bytes()
    orig_pub = pub_path.read_bytes()

    # Force Keyfile._write_data to fail on second write and on rollback so fallback runs.
    # Also ensure one file's restore error neither skips the other nor masks the root error.
    real_write = Keyfile._write_data
    write_count = {"n": 0}

    def fail_second_and_rollback(self, data, overwrite=False):
        write_count["n"] += 1
        if write_count["n"] == 1:
            return real_write(self, data, overwrite=overwrite)
        raise OSError("primary durability failure")

    monkeypatch.setattr(Keyfile, "_write_data", fail_second_and_rollback)
    # Remove secret file permission safeguard before fallback to verify 0o600 is enforced.
    secret_path.chmod(0o644)
    with pytest.raises(OSError, match="primary durability failure"):
        pq_migration.save_migrated_rotating_wallet(kp2, dest, "pw2", overwrite=True)
    assert secret_path.read_bytes() == orig_secret
    assert pub_path.read_bytes() == orig_pub
    assert stat.S_IMODE(secret_path.stat().st_mode) == 0o600

    # Secondary exception restoring one file must not skip the other or mask the original error.
    restored: list[Path] = []

    def flaky_restore(path, contents, *, is_secret=False):
        restored.append(path)
        if path == pub_path:
            raise OSError("secondary restore failure")
        pq_migration._restore_wallet_file.__wrapped__ if hasattr(
            pq_migration._restore_wallet_file, "__wrapped__"
        ) else None

    monkeypatch.setattr(pq_migration, "_restore_wallet_file", flaky_restore)
    pq_migration._rollback_modified_files(
        {pub_path, secret_path}, {pub_path: orig_pub, secret_path: orig_secret}, secret_path
    )
    assert set(restored) == {pub_path, secret_path}


def test_pyo3_exposes_distinct_evm_path_and_default_evm_path():
    str_path = bittensor_core.evm_path(0)
    vec_path = bittensor_core.default_evm_path(0)
    assert isinstance(str_path, str)
    assert str_path == "m/44'/60'/0'/0/0"
    assert isinstance(vec_path, list)
    assert len(vec_path) == 5
    assert all(isinstance(part, int) for part in vec_path)


def test_recover_pq_rejects_ml_dsa_44_before_dry_run_or_mnemonic_generation(tmp_path, monkeypatch):
    import typer

    from bittensor.cli.commands import wallet as wallet_cmd

    target = ss58_encode(bytes([0x99]) * 32)
    for dry_run in (True, False):
        ctx = SimpleNamespace(
            wallet_path=str(tmp_path),
            dry_run=dry_run,
            output=Mock(),
            run=Mock(side_effect=AssertionError("must reject before RPC")),
            confirm=Mock(side_effect=AssertionError("must reject before confirm")),
        )
        cli_ctx = SimpleNamespace(obj=ctx)
        monkeypatch.setattr(wallet_cmd, "ctx_of", lambda c: c.obj)
        with pytest.raises(typer.Exit) as exc:
            wallet_cmd.recover_pq(
                cli_ctx,
                target=target,
                migration_type="ml-dsa-44",
                pq_wallet_name="bad_rec",
                prepare_only=True,
            )
        assert exc.value.exit_code == 2
        ctx.output.mnemonic.assert_not_called()
        ctx.output.detail.assert_not_called()
        assert not (tmp_path / "bad_rec").exists()


def test_pq_hotkey_unlock_paths_resolve_hotkey_env_password(tmp_path, monkeypatch):
    import os

    from bittensor import pq_migration as pq
    from bittensor import wallets

    created_env_vars: list[str] = []

    def _set_env_pw(keyfile, value: str) -> None:
        created_env_vars.append(keyfile.save_password_to_env(value))

    source = wallets.open_wallet(name="src_env_hk", hotkey="miner", path=str(tmp_path))
    cold_kp = wallets.Keypair.create_from_seed(bytes([0x11]) * 32)
    hot_kp = wallets.Keypair.create_from_seed(bytes([0x22]) * 32)
    source.coldkey_file.set_keypair(
        cold_kp, encrypt=True, overwrite=True, password="cold-source-pw"
    )
    source.coldkeypub_file.set_keypair(cold_kp, encrypt=False, overwrite=True)
    source.hotkey_file.set_keypair(hot_kp, encrypt=True, overwrite=True, password="hot-source-pw")
    source.hotkeypub_file.set_keypair(hot_kp, encrypt=False, overwrite=True)

    try:
        _set_env_pw(source.coldkey_file, "cold-source-pw")
        _set_env_pw(source.hotkey_file, "hot-source-pw")
        monkeypatch.setattr(
            "bittensor.keyfiles._prompt_password",
            Mock(side_effect=AssertionError("must not prompt interactively")),
        )

        mini = pq.mini_secret(source, hot_kp, role="hotkey")
        assert mini == bytes([0x22]) * 32

        dest = wallets.open_wallet(name="dst_env_hk", hotkey="miner", path=str(tmp_path))
        pq_key = bittensor_core.PqMigrationKeypair.from_mini_secret(mini)
        pq.save_wallet(
            pq_key,
            source,
            dest,
            "hot-dest-pw",
            pq_key_type="ml-dsa-65",
            overwrite=True,
            role="hotkey",
        )

        _set_env_pw(dest.coldkey_file, "wrong-cold-dest-pw")
        _set_env_pw(dest.hotkey_file, "hot-dest-pw")

        unlocked = pq.unlock_pq_signer(dest, role="hotkey")
        assert bytes(unlocked.public_key) == bytes(pq_key.public_key)

        signer = pq.PqMigrationSigner(dest, role="hotkey")
        assert bytes(signer.pq_public_key) == bytes(pq_key.public_key)
        assert len(bytes(signer.sign(b"hotkey-role-check"))) > 0
    finally:
        for env_name in created_env_vars:
            os.unsetenv(env_name)
