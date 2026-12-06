"""Offline argument, phrase-safety, and encoding tests for seed migration."""

import asyncio
from io import StringIO
from types import SimpleNamespace
from unittest.mock import Mock

import bittensor_core
import pytest
import typer
from typer.testing import CliRunner

from bittensor import pq_migration as pq
from bittensor import seed_migration as seed
from bittensor.cli.main import app

ABANDON = (
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
)
LEDGER = "5De8b1jPECML4jHRqeHoPonvYZaSufMheRcvGyt3Fhy6xxyk"
EVM = "0x9858EfFD232B4033E47d90003D41EC34EcaEda94"


# A binding retry succeeds only for the exact derived key.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_seed_binding_idempotence_requires_an_exact_match():
    public = bytes([7]) * 1952
    digest = bytes([8]) * 32
    bound = {"scheme": "MlDsa65", "public": public}
    committed = {"alg": "MlDsa65", "hash": digest}
    assert seed.binding_matches(bound, None, public, digest, "MlDsa65")
    assert seed.binding_matches(None, committed, public, digest, "MlDsa65")
    assert not seed.binding_matches(bound, committed, public, digest, "MlDsa65")
    assert not seed.binding_matches(bound, None, bytes([9]) * 1952, digest, "MlDsa65")
    assert not seed.binding_matches(bound, None, public, digest, "P384Rolling")
    assert not seed.binding_matches(None, committed, public, bytes([9]) * 32, "MlDsa65")
    assert not seed.binding_matches(
        None, {"alg": "P384Rolling", "hash": digest}, public, digest, "MlDsa65"
    )


# H160 and mapped-account bindings must consistently match the derived key.
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_h160_binding_precheck_accepts_only_matching_mirrors():
    from bittensor.cli.commands.evm import pq as evm_pq

    public = bytes([7]) * 1952
    digest = bytes([8]) * 32
    address = "0x" + (bytes([4]) * 20).hex()
    mapped = bytes([3]) * 32
    direct = {"scheme": "MlDsa65", "public": public}
    committed = {"alg": "P384Rolling", "hash": "0x" + digest.hex()}
    for records in [
        (direct, None, direct, None),
        (None, committed, None, committed),
    ]:
        existing = asyncio.run(
            evm_pq._bind_precheck(_binding_client(*records), address, mapped)
        )
        assert existing == {
            "bound": records[0],
            "committed": records[1],
            "mapped_bound": records[2],
            "mapped_committed": records[3],
        }
    with pytest.raises(ValueError, match="inconsistent"):
        asyncio.run(
            evm_pq._bind_precheck(
                _binding_client(direct, None, None, None), address, mapped
            )
        )


class _binding_client:
    def __init__(self, bound, committed, mapped_bound, mapped_committed):
        self.records = {
            ("PqKeyOfH160",): bound,
            ("PqCommitmentOfH160",): committed,
            ("PqKeyOf",): mapped_bound,
            ("PqCommitmentOf",): mapped_committed,
        }

    async def query(self, storage, args=None):
        if storage == ("PqKeys", "EcFrozen"):
            return False
        return self.records[storage[1:]]


def test_core_seed_derivation_matches_independent_vectors():

    phrase_seed = bytes(bittensor_core.bip39_seed_from_mnemonic(ABANDON, ""))
    assert len(phrase_seed) == 64
    path = bittensor_core.parse_bip32_path("m/44'/354'/0'/0'/0'")
    assert bytes(bittensor_core.derive_ledger_address(phrase_seed, path)) == bytes.fromhex(
        "45ba94a6b068f7330138bdb2f94e4c3fb89fc8b972c62cc398bd9e97147f79cb"
    )
    path = bittensor_core.parse_bip32_path("m/44'/60'/0'/0/0")
    assert bytes(bittensor_core.derive_evm_address(phrase_seed, path)) == bytes.fromhex(EVM[2:])
    with pytest.raises(ValueError, match=r"checksum|Checksum"):
        bittensor_core.bip39_seed_from_mnemonic(ABANDON[:-5] + "abandon", "")
    for path in ("44'/60'/0'/0/0", "m", "m/0/0/0/0/0/0/0/0/0", "m/2147483648"):
        with pytest.raises(ValueError):
            bittensor_core.parse_bip32_path(path)


def test_mnemonic_stdin_accepts_one_line_and_never_echoes(monkeypatch):
    monkeypatch.setattr(seed.sys, "stdin", StringIO(ABANDON + "\n"))
    assert seed.read_mnemonic(stdin=True) == ABANDON
    monkeypatch.setattr(seed.sys, "stdin", StringIO(ABANDON + "\nextra\n"))
    with pytest.raises(ValueError, match="exactly one"):
        seed.read_mnemonic(stdin=True)
    monkeypatch.setattr(seed.sys, "stdin", StringIO("\n"))
    with pytest.raises(ValueError, match="required"):
        seed.read_mnemonic(stdin=True)


def test_noninteractive_input_requires_stdin_flag(monkeypatch):
    stdin = Mock(isatty=Mock(return_value=False))
    monkeypatch.setattr(seed.sys, "stdin", stdin)
    with pytest.raises(ValueError, match="--mnemonic-stdin"):
        seed.read_mnemonic(stdin=False)


def test_cli_has_no_mnemonic_argv_or_environment_option():
    for command in (
        ["evm", "migrate", "--help"],
        ["evm", "pq-status", "--help"],
    ):
        result = CliRunner().invoke(app, command)
        assert result.exit_code == 0, result.output
        assert "--mnemonic-stdin" in result.output or "pq-status" in command
        assert "--mnemonic " not in result.output
        assert "ACTIVE" in result.output

    for command in (["wallet", "migrate", "--help"],):
        result = CliRunner().invoke(app, command)
        assert result.exit_code == 0, result.output
        assert "--ledger" in result.output
        assert "--mnemonic-stdin" in result.output
        assert "--mnemonic " not in result.output


def test_seed_mode_arguments_fail_before_local_wallet_access():
    for options in (
        ("--ledger",),
        ("--ledger", "--zk"),
        ("--ledger", "--address", LEDGER, "--seed-stdin"),
        ("--zk", "--address", LEDGER),
        ("--zk", "--mnemonic-stdin"),
    ):
        result = CliRunner().invoke(
            app,
            ["--yes", "wallet", "migrate", "--pq-wallet-name", "new", *options],
        )
        assert result.exit_code != 0
        assert result.output

    for size in (1, 63, 64, 16_383, 16_384):
        data = bytes([7]) * size
        extrinsic = seed.unsigned_extrinsic(data)
        payload = bytes(extrinsic.data)
        body = b"\x04" + data
        assert payload.endswith(body)
        prefix = payload[: -len(body)]
        if len(body) < 64:
            assert prefix == bytes([len(body) << 2])
        elif len(body) < 1 << 14:
            assert int.from_bytes(prefix, "little") >> 2 == len(body)
            assert len(prefix) == 2
        else:
            assert int.from_bytes(prefix, "little") >> 2 == len(body)
            assert len(prefix) == 4
        assert len(extrinsic.extrinsic_hash) == 66


def test_mini_secret_rolling_commitment_matches_saved_wallet(monkeypatch):
    mini = bytes.fromhex("fac7959dbfe72f052e5a0c3c8d6530f202b02fd8f9f5ca3580ec8deb7797479e")
    public = pq.Keypair.create_from_seed(mini)
    wallet = SimpleNamespace(coldkeypub=public, get_coldkey=Mock(return_value=public))
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(mini)
    rolling = bittensor_core.P384RollingKeypair.from_mini_secret(bytes(key.pq_seed_bytes), 0)
    saved = {}
    captured = {}
    context = SimpleNamespace(
        output=SimpleNamespace(detail=Mock(), error=Mock()),
        wallet_path="unused",
        wallet=Mock(return_value=wallet),
        confirm=Mock(),
    )
    monkeypatch.setattr(pq, "save_wallet", lambda *args, **kwargs: saved.update(key=args[0]))
    monkeypatch.setattr(seed.pq, "mini_secret", lambda *args, **kwargs: mini)
    monkeypatch.setattr(
        seed.wallets,
        "open_wallet",
        Mock(
            return_value=SimpleNamespace(
                coldkey_file=Mock(path="unused"), coldkeypub_file=Mock(path="unused")
            )
        ),
    )
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *args: "test-password")
    proof_public = []

    def prove(_mini, public_key, algorithm, _genesis):
        proof_public.append(bytes(public_key))
        assert algorithm == 0
        return bytes.fromhex("00")

    monkeypatch.setattr(bittensor_core, "migrate_proof", prove, raising=False)

    class Substrate:
        async def compose_call(self, pallet, function, params):
            captured.update(params)
            return SimpleNamespace(data=bytes.fromhex("00"))

        async def submit_extrinsic(self, *args, **kwargs):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x00")

        async def query(self, *args):
            return {"alg": "P384Rolling", "hash": bytes(rolling.commitment)}

    def run(callback):
        if callback.__name__ == "check":
            return ("00" * 32, None, None)
        return asyncio.run(callback(SimpleNamespace(_substrate=SimpleNamespace(raw=Substrate()))))

    context.run = Mock(side_effect=run)
    seed.migrate_seed(
        context,
        kind="mini-secret",
        address=public.ss58_address,
        derivation_path="",
        pq_wallet_name="rolling-pq",
        mnemonic_stdin=False,
        migration_type="p384-rolling",
    )
    assert saved["key"].pq_seed_bytes == key.pq_seed_bytes
    assert proof_public == [bytes(rolling.public_key)]
    assert captured["commitment"] == {"alg": "P384Rolling", "hash": bytes(rolling.commitment)}


def test_address_mismatch_is_rejected_before_wallet_or_prover(monkeypatch, tmp_path):
    output = SimpleNamespace(error=Mock(), detail=Mock())
    context = SimpleNamespace(
        output=output,
        wallet_path=str(tmp_path),
        run=Mock(side_effect=AssertionError("network must not be contacted")),
        confirm=Mock(side_effect=AssertionError("confirmation must not be requested")),
    )
    prover = Mock(side_effect=AssertionError("prover must not run"))
    monkeypatch.setattr(bittensor_core, "prove_evm_migration", prover, raising=False)
    # Exercise the actual mismatch using a real, public test vector. No phrase
    # is logged or supplied through argv, environment, or a file.
    monkeypatch.setattr(seed, "read_mnemonic", lambda *, stdin: ABANDON)
    with pytest.raises(typer.Exit):
        seed.migrate_seed(
            context,
            kind="evm",
            address="0x0000000000000000000000000000000000000000",
            derivation_path="m/44'/60'/0'/0/0",
            pq_wallet_name="unused",
            mnemonic_stdin=True,
        )
    prover.assert_not_called()
    assert not list(tmp_path.iterdir())
    assert all(ABANDON not in str(call) for call in output.error.call_args_list)
