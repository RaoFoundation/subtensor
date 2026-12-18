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
        existing = asyncio.run(evm_pq._bind_precheck(_binding_client(*records), address, mapped))
        assert existing == {
            "bound": records[0],
            "committed": records[1],
            "mapped_bound": records[2],
            "mapped_committed": records[3],
        }
    with pytest.raises(ValueError, match="inconsistent"):
        asyncio.run(
            evm_pq._bind_precheck(_binding_client(direct, None, None, None), address, mapped)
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
    rolling = key.p384_rolling_keypair(0)
    saved = {}
    captured = {}
    submit_kwargs = {}
    query_block_hashes = []
    context = SimpleNamespace(
        output=SimpleNamespace(detail=Mock(), error=Mock()),
        wallet_path="unused",
        wallet=Mock(return_value=wallet),
        confirm=Mock(),
        dry_run=False,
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
            submit_kwargs.update(kwargs)
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x00")

        async def query(self, *args, block_hash=None):
            query_block_hashes.append(block_hash)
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
    assert submit_kwargs.get("wait_for_finalization") is True
    assert query_block_hashes == ["0x00"]


def test_address_mismatch_is_rejected_before_wallet_or_prover(monkeypatch, tmp_path):
    events: list[str] = []
    output = SimpleNamespace(error=Mock(), detail=Mock())
    context = SimpleNamespace(
        output=output,
        wallet_path=str(tmp_path),
        dry_run=False,
        run=Mock(side_effect=AssertionError("network must not be contacted")),
        confirm=Mock(side_effect=lambda _prompt: events.append("confirm")),
    )
    prover = Mock(side_effect=AssertionError("prover must not run"))
    monkeypatch.setattr(bittensor_core, "prove_evm_migration", prover, raising=False)
    monkeypatch.setattr(bittensor_core, "prove_evm_mnemonic_migration", prover, raising=False)
    # Exercise the actual mismatch using a real, public test vector. No phrase
    # is logged or supplied through argv, environment, or a file.
    monkeypatch.setattr(
        seed, "read_mnemonic", lambda *, stdin: events.append("read_mnemonic") or ABANDON
    )
    with pytest.raises(typer.Exit):
        seed.migrate_seed(
            context,
            kind="evm",
            address="0x0000000000000000000000000000000000000000",
            derivation_path="m/44'/60'/0'/0/0",
            pq_wallet_name="unused",
            mnemonic_stdin=True,
        )
    # Consent must occur before reading the recovery phrase (#82).
    assert events == ["confirm", "read_mnemonic"]
    prover.assert_not_called()
    assert not list(tmp_path.iterdir())
    assert all(ABANDON not in str(call) for call in output.error.call_args_list)


def test_refused_consent_aborts_before_reading_recovery_phrase(monkeypatch, tmp_path):
    output = SimpleNamespace(error=Mock(), detail=Mock())
    context = SimpleNamespace(
        output=output,
        wallet_path=str(tmp_path),
        dry_run=False,
        run=Mock(side_effect=AssertionError("network must not be contacted")),
        confirm=Mock(side_effect=typer.Exit(1)),
    )
    read_mock = Mock(side_effect=AssertionError("phrase must not be read before consent"))
    monkeypatch.setattr(bittensor_core, "prove_evm_migration", Mock(), raising=False)
    monkeypatch.setattr(bittensor_core, "prove_evm_mnemonic_migration", Mock(), raising=False)
    monkeypatch.setattr(seed, "read_mnemonic", read_mock)
    with pytest.raises(typer.Exit):
        seed.migrate_seed(
            context,
            kind="evm",
            address=EVM,
            derivation_path="m/44'/60'/0'/0/0",
            pq_wallet_name="unused",
            mnemonic_stdin=True,
        )
    read_mock.assert_not_called()


def test_seed_migration_dry_run_skips_consent_reading_and_proving(monkeypatch, tmp_path):
    output = SimpleNamespace(error=Mock(), detail=Mock())
    context = SimpleNamespace(
        output=output,
        wallet_path=str(tmp_path),
        dry_run=True,
        run=Mock(side_effect=AssertionError("network must not be contacted")),
        confirm=Mock(side_effect=AssertionError("confirm must not run on dry_run")),
    )
    prover = Mock(side_effect=AssertionError("prover must not run on dry_run"))
    read_mock = Mock(side_effect=AssertionError("phrase must not be read on dry_run"))
    monkeypatch.setattr(bittensor_core, "prove_evm_migration", prover, raising=False)
    monkeypatch.setattr(bittensor_core, "prove_evm_mnemonic_migration", prover, raising=False)
    monkeypatch.setattr(seed, "read_mnemonic", read_mock)
    seed.migrate_seed(
        context,
        kind="evm",
        address=EVM,
        derivation_path="m/44'/60'/0'/0/0",
        pq_wallet_name="unused",
        mnemonic_stdin=True,
    )
    assert output.detail.call_args.args[1]["dry_run"] is True
    prover.assert_not_called()
    read_mock.assert_not_called()
    assert not list(tmp_path.iterdir())


def test_passphrase_stdin_parsing_and_cli_flags(monkeypatch):
    monkeypatch.setattr(seed.sys, "stdin", StringIO(ABANDON + "\nmy-passphrase\n"))
    assert seed.read_mnemonic_and_passphrase(mnemonic_stdin=True, passphrase_stdin=True) == (
        ABANDON,
        "my-passphrase",
    )
    # Explicit empty line is accepted as an empty BIP-39 passphrase.
    monkeypatch.setattr(seed.sys, "stdin", StringIO(ABANDON + "\n\n"))
    assert seed.read_mnemonic_and_passphrase(mnemonic_stdin=True, passphrase_stdin=True) == (
        ABANDON,
        "",
    )
    # EOF on passphrase line is rejected.
    monkeypatch.setattr(seed.sys, "stdin", StringIO(ABANDON + "\n"))
    with pytest.raises(ValueError, match="EOF"):
        seed.read_mnemonic_and_passphrase(mnemonic_stdin=True, passphrase_stdin=True)
    # Trailing third line is rejected.
    monkeypatch.setattr(seed.sys, "stdin", StringIO(ABANDON + "\npass\nextra\n"))
    with pytest.raises(ValueError, match="two stdin lines"):
        seed.read_mnemonic_and_passphrase(mnemonic_stdin=True, passphrase_stdin=True)
    # --passphrase-stdin requires --mnemonic-stdin.
    with pytest.raises(ValueError, match="--mnemonic-stdin"):
        seed.read_mnemonic_and_passphrase(mnemonic_stdin=False, passphrase_stdin=True)

    for cmd in (["wallet", "migrate", "--help"], ["evm", "migrate", "--help"]):
        res = CliRunner().invoke(app, cmd)
        assert res.exit_code == 0, res.output
        assert "--passphrase-stdin" in res.output


def test_ed25519_mini_secret_zk_passes_classical_scheme_1(monkeypatch):
    mini = bytes([11]) * 32
    ed_key = pq.Keypair.create_from_seed(mini, seed.wallets.CRYPTO_ED25519)
    wallet = SimpleNamespace(coldkeypub=ed_key, get_coldkey=Mock(return_value=ed_key))
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(mini)
    seen_scheme = []

    def prove(_mini, _pub, alg, _genesis, classical_scheme=0):
        assert alg == 1
        seen_scheme.append(classical_scheme)
        return bytes.fromhex("00")

    monkeypatch.setattr(bittensor_core, "migrate_proof", prove, raising=False)
    monkeypatch.setattr(pq, "save_wallet", lambda *a, **kw: None)
    monkeypatch.setattr(seed.pq, "mini_secret", lambda *a, **kw: mini)
    monkeypatch.setattr(
        seed.wallets,
        "open_wallet",
        Mock(
            return_value=SimpleNamespace(
                coldkey_file=Mock(path="unused"), coldkeypub_file=Mock(path="unused")
            )
        ),
    )
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "pw")

    commit_hash = bytes.fromhex(pq.commitment(bytes(key.public_key), "MlDsa65"))

    class Substrate:
        async def compose_call(self, pallet, function, params):
            return SimpleNamespace(data=bytes.fromhex("00"))

        async def submit_extrinsic(self, *args, **kwargs):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x01")

        async def query(self, *args, block_hash=None):
            return {"alg": "MlDsa65", "hash": commit_hash}

    def run(callback):
        if callback.__name__ == "check":
            return ("00" * 32, None, None)
        return asyncio.run(callback(SimpleNamespace(_substrate=SimpleNamespace(raw=Substrate()))))

    context = SimpleNamespace(
        output=SimpleNamespace(detail=Mock(), error=Mock()),
        wallet_path="unused",
        wallet=Mock(return_value=wallet),
        confirm=Mock(),
        run=Mock(side_effect=run),
        dry_run=False,
    )
    seed.migrate_seed(
        context,
        kind="mini-secret",
        address=ed_key.ss58_address,
        derivation_path="",
        pq_wallet_name="ed-pq",
        mnemonic_stdin=False,
        migration_type="ml-dsa-65",
    )
    assert seen_scheme == [1]


def test_already_bound_rolling_recovery_saves_local_wallet(monkeypatch, tmp_path):
    mini = bytes([12]) * 32
    public = pq.Keypair.create_from_seed(mini)
    wallet = SimpleNamespace(coldkeypub=public, get_coldkey=Mock(return_value=public))
    key = bittensor_core.PqMigrationKeypair.from_mini_secret(mini)
    spent_rolling = key.p384_rolling_keypair(5)
    saved = []

    monkeypatch.setattr(bittensor_core, "migrate_proof", Mock(), raising=False)
    monkeypatch.setattr(pq, "save_wallet", lambda *a, **kw: saved.append((a, kw)))
    monkeypatch.setattr(seed.pq, "mini_secret", lambda *a, **kw: mini)
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "pw")

    context = SimpleNamespace(
        output=SimpleNamespace(detail=Mock(), error=Mock()),
        wallet_path=str(tmp_path),
        wallet=Mock(return_value=wallet),
        confirm=Mock(),
        run=Mock(
            return_value=(
                "00" * 32,
                None,
                {"alg": "P384Rolling", "hash": "0x" + bytes(spent_rolling.commitment).hex()},
            )
        ),
        dry_run=False,
    )
    seed.migrate_seed(
        context,
        kind="mini-secret",
        address=public.ss58_address,
        derivation_path="",
        pq_wallet_name="recovered-rolling",
        mnemonic_stdin=False,
        migration_type="p384-rolling",
    )
    assert len(saved) == 1
    fields = context.output.detail.call_args.args[1]
    assert fields["already_bound"] is True
    assert fields["wallet_saved"] is True
    assert fields["rolling_index"] == 5


@pytest.mark.parametrize(
    ("bound", "commitment", "mirrored", "mirrored_commitment", "frozen", "expected_substr"),
    [
        (
            {"scheme": "MlDsa65", "public": bytes([1]) * 1952},
            None,
            {"scheme": "MlDsa65", "public": bytes([1]) * 1952},
            None,
            False,
            "use PQ-signed evm_call",
        ),
        (
            {"scheme": "MlDsa65", "public": bytes([1]) * 1952},
            None,
            None,
            None,
            False,
            "without a matching native mirror",
        ),
        (
            None,
            None,
            None,
            None,
            True,
            "Chain-wide EC freeze is active",
        ),
        (
            None,
            None,
            None,
            None,
            False,
            "ordinary Ethereum ECDSA transactions remain available",
        ),
    ],
)
def test_h160_status_note_covers_all_four_states(
    bound, commitment, mirrored, mirrored_commitment, frozen, expected_substr
):
    output = SimpleNamespace(detail=Mock(), error=Mock())
    app_ctx = SimpleNamespace(
        output=output,
        run=lambda _fn: (bound, commitment, mirrored, mirrored_commitment, frozen),
    )
    seed.h160_status(app_ctx, EVM)
    fields = output.detail.call_args.args[1]
    assert expected_substr in fields["note"]


def test_disconnected_offline_proof_and_online_submission(tmp_path, monkeypatch):
    import json
    import stat

    genesis_hex = "0x" + "11" * 32
    proof_file = tmp_path / "ledger-proof.json"
    monkeypatch.setattr(
        bittensor_core, "prove_ledger_migration", lambda *a: b"\xde\xad\xbe\xef", raising=False
    )
    monkeypatch.setattr(
        bittensor_core,
        "prove_ledger_mnemonic_migration",
        lambda *a: b"\xde\xad\xbe\xef",
        raising=False,
    )
    monkeypatch.setattr(seed, "read_mnemonic_and_passphrase", lambda **kw: (ABANDON, ""))
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "offline-pw")

    offline_output = SimpleNamespace(detail=Mock(), error=Mock())
    offline_ctx = SimpleNamespace(
        output=offline_output,
        wallet_path=str(tmp_path / "offline-wallets"),
        confirm=Mock(),
        run=Mock(side_effect=AssertionError("offline proof generation must make zero RPC calls")),
        dry_run=False,
    )
    seed.migrate_seed(
        offline_ctx,
        kind="ledger",
        address=LEDGER,
        derivation_path="m/44'/354'/0'/0'/0'",
        pq_wallet_name="offline-ledger-pq",
        mnemonic_stdin=True,
        migration_type="ml-dsa-65",
        genesis_hash=genesis_hex,
        proof_out=proof_file,
    )
    assert offline_ctx.run.call_count == 0
    assert proof_file.is_file()
    assert stat.S_IMODE(proof_file.stat().st_mode) == 0o600
    assert (tmp_path / "offline-wallets" / "offline-ledger-pq" / "coldkey").is_file()
    package = json.loads(proof_file.read_text())
    assert package["version"] == 1
    assert package["kind"] == "ledger"
    assert package["address"] == LEDGER
    assert package["genesis_hash"] == genesis_hex
    assert package["proof"] == "0xdeadbeef"
    assert offline_output.detail.call_args.args[1]["offline"] is True
    assert offline_output.detail.call_args.args[1]["submitted"] is False

    # Online submission verifies genesis hash mismatch.
    class WrongGenesisSubstrate:
        async def genesis_hash(self):
            return "0x" + "22" * 32

    bad_output = SimpleNamespace(detail=Mock(), error=Mock())
    bad_ctx = SimpleNamespace(
        output=bad_output,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=WrongGenesisSubstrate())))
        ),
    )
    with pytest.raises(typer.Exit):
        seed.submit_proof_package(bad_ctx, proof_path=proof_file, expected_kind="ledger")
    assert "genesis hash" in bad_output.error.call_args.args[0]

    # Online submission rejects unfinalized best-block binding (#83).
    class UnfinalizedSubstrate:
        async def genesis_hash(self):
            return genesis_hex

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if block_hash is not None:
                return None
            return (
                {"alg": "MlDsa65", "hash": package["commitment"]["hash"]}
                if storage == "PqCommitmentOf"
                else None
            )

    unfin_output = SimpleNamespace(detail=Mock(), error=Mock())
    unfin_ctx = SimpleNamespace(
        output=unfin_output,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=UnfinalizedSubstrate())))
        ),
    )
    with pytest.raises(typer.Exit):
        seed.submit_proof_package(unfin_ctx, proof_path=proof_file, expected_kind="ledger")
    assert "unfinalized" in unfin_output.error.call_args.args[0]

    # Online submission succeeds without any local secrets or prover.
    submitted_calls = []

    class OnlineSubstrate:
        async def genesis_hash(self):
            return genesis_hex

        async def get_chain_finalised_head(self):
            return "0x" + "bb" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if block_hash == "0x" + "cc" * 32 and storage == "PqCommitmentOf":
                return {"alg": "MlDsa65", "hash": package["commitment"]["hash"]}
            return None

        async def compose_call(self, pallet, function, params):
            submitted_calls.append((pallet, function, params))
            return SimpleNamespace(data=b"\x01\x02")

        async def submit_extrinsic(self, extrinsic, **kwargs):
            assert kwargs["wait_for_finalization"] is True
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x" + "cc" * 32)

    online_output = SimpleNamespace(detail=Mock(), error=Mock())
    online_ctx = SimpleNamespace(
        output=online_output,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=OnlineSubstrate())))
        ),
    )
    seed.submit_proof_package(online_ctx, proof_path=proof_file, expected_kind="ledger")
    assert submitted_calls[0][0] == "PqKeys"
    assert submitted_calls[0][1] == "migrate_with_seed_commitment"
    assert submitted_calls[0][2]["proof"] == b"\xde\xad\xbe\xef"
    assert online_output.detail.call_args.args[1]["bound"] is True
    assert online_output.detail.call_args.args[1]["stored_key_verified"] is True

    # CLI flags are exposed for both wallet migrate and evm migrate.
    for cmd in (["wallet", "migrate", "--help"], ["evm", "migrate", "--help"]):
        res = CliRunner().invoke(app, cmd)
        assert res.exit_code == 0, res.output
        assert "--proof-out" in res.output
        assert "--proof-in" in res.output
        assert "--genesis-hash" in res.output


def test_submit_proof_package_completes_one_sided_evm_commitment(tmp_path):
    import json

    genesis_hex = "0x" + "33" * 32
    commit_hex = "0x" + "44" * 32
    proof_file = tmp_path / "evm-proof.json"
    proof_file.write_text(
        json.dumps(
            {
                "version": 1,
                "kind": "evm",
                "address": EVM,
                "scheme": "ml-dsa-65",
                "genesis_hash": genesis_hex,
                "commitment": {"alg": "MlDsa65", "hash": commit_hex},
                "proof": "0xabcd",
            }
        )
    )
    submitted = []

    mapped_ss58 = seed.ss58_encode(
        seed.hashlib.blake2b(b"evm:" + bytes.fromhex(EVM[2:]), digest_size=32).digest(), 42
    )

    class OneSidedEvmSubstrate:
        async def genesis_hash(self):
            return genesis_hex

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if block_hash == "0x" + "aa" * 32:
                # H160 commitment exists, native mirror missing -> must NOT short-circuit!
                if storage == "PqCommitmentOfH160":
                    return {"alg": "MlDsa65", "hash": commit_hex}
                return None
            if block_hash == "0x" + "dd" * 32:
                if storage in ("PqCommitmentOfH160", "PqCommitmentOf"):
                    return {"alg": "MlDsa65", "hash": commit_hex}
                if storage == "PqCommitmentAccountOfH160":
                    return mapped_ss58
                if storage == "PqCommitmentH160OfAccount":
                    return EVM
            return None

        async def compose_call(self, pallet, function, params):
            submitted.append((pallet, function, params))
            return SimpleNamespace(data=b"\x01")

        async def submit_extrinsic(self, extrinsic, **kwargs):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x" + "dd" * 32)

    output = SimpleNamespace(detail=Mock(), error=Mock())
    app_ctx = SimpleNamespace(
        output=output,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=OneSidedEvmSubstrate())))
        ),
    )
    seed.submit_proof_package(app_ctx, proof_path=proof_file, expected_kind="evm")
    assert len(submitted) == 1
    assert submitted[0][1] == "migrate_h160_with_commitment"
    assert output.detail.call_args.args[1]["mirrored_key_verified"] is True


# Offline --proof-out must never overwrite source/destination wallet keyfiles or existing files
# silently (#82 follow-up).
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_offline_proof_out_refuses_to_overwrite_wallets_or_existing_files(tmp_path, monkeypatch):
    genesis_hex = "0x" + "11" * 32
    wallet_root = tmp_path / "wallets"
    src_wallet = seed.wallets.open_wallet(name="source", path=str(wallet_root))
    src_kp = pq.Keypair.create_from_seed(bytes([9]) * 32)
    src_wallet._set_coldkey(
        src_kp,
        encrypt=False,
        overwrite=True,
        save_coldkey_to_env=False,
        coldkey_password=None,
    )
    src_wallet._set_coldkeypub(src_kp, overwrite=True)
    src_before = (wallet_root / "source" / "coldkey").read_bytes()

    unrelated_wallet_file = tmp_path / "external_coldkey"
    unrelated_wallet_file.write_text('{"ss58Address": "5abc", "secretSeed": "0x11"}')
    existing_non_wallet = tmp_path / "existing.json"
    existing_non_wallet.write_text('{"old": true}')

    monkeypatch.setattr(bittensor_core, "migrate_proof", Mock(return_value=b"\xaa"), raising=False)
    monkeypatch.setattr(
        bittensor_core, "prove_ledger_migration", Mock(return_value=b"\xaa"), raising=False
    )

    def _ctx():
        return SimpleNamespace(
            output=SimpleNamespace(detail=Mock(), error=Mock()),
            wallet_path=str(wallet_root),
            wallet=lambda: src_wallet,
            confirm=Mock(side_effect=AssertionError("must reject --proof-out before confirm")),
            run=Mock(side_effect=AssertionError("must make zero RPC calls")),
            dry_run=False,
        )

    # Refused even with overwrite=True: source coldkey, destination coldkey/coldkeypub,
    # any path under wallet_path, or any existing wallet keyfile outside wallet_path.
    for bad_target in (
        wallet_root / "source" / "coldkey",
        wallet_root / "pq_dest" / "coldkey",
        wallet_root / "pq_dest" / "coldkeypub.txt",
        wallet_root / "proof.json",
        unrelated_wallet_file,
    ):
        ctx = _ctx()
        with pytest.raises(typer.Exit) as exc:
            seed.migrate_seed(
                ctx,
                kind="mini-secret",
                address=src_kp.ss58_address,
                derivation_path="",
                pq_wallet_name="pq_dest",
                mnemonic_stdin=False,
                migration_type="ml-dsa-65",
                overwrite=True,
                genesis_hash=genesis_hex,
                proof_out=bad_target,
            )
        assert exc.value.exit_code == 2
        assert "refusing" in ctx.output.error.call_args.args[0]

    # Existing non-wallet file refused without --overwrite.
    ctx = _ctx()
    with pytest.raises(typer.Exit) as exc:
        seed.migrate_seed(
            ctx,
            kind="mini-secret",
            address=src_kp.ss58_address,
            derivation_path="",
            pq_wallet_name="pq_dest",
            mnemonic_stdin=False,
            migration_type="ml-dsa-65",
            overwrite=False,
            genesis_hash=genesis_hex,
            proof_out=existing_non_wallet,
        )
    assert exc.value.exit_code == 1
    assert "already exists" in ctx.output.error.call_args.args[0]
    assert (wallet_root / "source" / "coldkey").read_bytes() == src_before
    assert unrelated_wallet_file.read_text() == '{"ss58Address": "5abc", "secretSeed": "0x11"}'
    assert existing_non_wallet.read_text() == '{"old": true}'


def test_h160_status_reports_refused_ecdsa_for_native_only_one_sided_record():
    for mirrored, mirrored_commitment in [
        ({"scheme": "MlDsa65", "public": bytes([1]) * 1952}, None),
        (None, {"alg": "MlDsa65", "hash": "0x" + "22" * 32}),
    ]:
        output = SimpleNamespace(detail=Mock(), error=Mock())
        app_ctx = SimpleNamespace(
            output=output,
            run=lambda _fn, m=mirrored, mc=mirrored_commitment: (None, None, m, mc, False),
        )
        seed.h160_status(app_ctx, EVM)
        fields = output.detail.call_args.args[1]
        assert fields["evm_enforcement"] is False
        assert "ordinary Ethereum ECDSA transactions are refused" in fields["note"]
        assert "PQ-signed evm_call is inactive" in fields["note"]


# `h160_status` must require both reverse commitment links (`PqCommitmentAccountOfH160` and
# `PqCommitmentH160OfAccount`) before reporting `evm_enforcement = True`, and online
# `evm migrate` / `submit_proof_package` must repair missing native mirrors, missing
# commitment links, one-sided direct ML-DSA bindings, and rotated P-384 commitments (#37).
# PROTECTED_REGRESSION: changes require explicit human approval.
def test_evm_status_and_seed_migration_enforce_mirrors_links_and_rotated_p384(
    tmp_path, monkeypatch
):
    import json

    mapped_ss58 = seed.ss58_encode(
        seed.hashlib.blake2b(b"evm:" + bytes.fromhex(EVM[2:]), digest_size=32).digest(), 42
    )
    genesis_hex = "0x" + "55" * 32
    path = bittensor_core.parse_bip32_path("m/44'/60'/0'/0/0")
    phrase_seed = bytes(bittensor_core.bip39_seed_from_mnemonic(ABANDON, ""))
    derived_pq_seed = bytes(bittensor_core.derive_evm_pq_seed(phrase_seed, path))
    pq_key = bittensor_core.PqMigrationKeypair.from_pq_seed(derived_pq_seed)
    mldsa_pub = bytes(pq_key.public_key)
    mldsa_commit = {
        "alg": "MlDsa65",
        "hash": "0x"
        + seed.hashlib.blake2b(
            b"bittensor/pq-keys/commitment/v1\x01" + mldsa_pub, digest_size=32
        ).hexdigest(),
    }
    rotated_p384 = pq_key.p384_rolling_keypair(2)
    rotated_commit = {
        "alg": "P384Rolling",
        "hash": "0x" + bytes(rotated_p384.commitment).hex(),
    }

    # 1. h160_status reports evm_enforcement=False when both commitments match but reverse links
    # are missing, and True only when both PqCommitmentAccountOfH160 and PqCommitmentH160OfAccount
    # match.
    for link_account, link_h160, expected_active in [
        (None, EVM, False),
        (mapped_ss58, None, False),
        (None, None, False),
        (mapped_ss58, EVM, True),
    ]:
        output = SimpleNamespace(detail=Mock(), error=Mock())

        class StatusSubstrate:
            async def query(self, pallet, storage, args, la=link_account, lh=link_h160):
                if storage in ("PqCommitmentOfH160", "PqCommitmentOf"):
                    return mldsa_commit
                if storage == "PqCommitmentAccountOfH160":
                    return la
                if storage == "PqCommitmentH160OfAccount":
                    return lh
                if storage == "EcFrozen":
                    return False
                return None

        app_ctx = SimpleNamespace(
            output=output,
            run=lambda cb: asyncio.run(
                cb(SimpleNamespace(_substrate=SimpleNamespace(raw=StatusSubstrate())))
            ),
        )
        seed.h160_status(app_ctx, EVM)
        fields = output.detail.call_args.args[1]
        assert fields["evm_enforcement"] is expected_active
        assert fields["commitment_links_match"] is expected_active
        assert fields["commitment_mirror_matches"] is expected_active
        if not expected_active:
            assert "reverse account links are missing" in fields["note"]
            assert "PQ-signed evm_call is inactive" in fields["note"]

    # 2. Online `evm migrate` must NOT short-circuit when H160 commitment exists without native
    # mirror, OR when both commitments match without reverse links; and must prove rotated P-384
    # index > 0 and one-sided direct ML-DSA bindings accurately.
    proven_publics = []

    def fake_prove_evm(*args):
        # prove_evm_mnemonic_migration(phrase, path, derived, migration_public, key_alg, ...)
        # or prove_evm_migration(seed, path, derived, migration_public, key_alg, ...)
        proven_publics.append(bytes(args[3]))
        return b"\xaa\xbb"

    monkeypatch.setattr(
        bittensor_core, "prove_evm_mnemonic_migration", fake_prove_evm, raising=False
    )
    monkeypatch.setattr(bittensor_core, "prove_evm_migration", fake_prove_evm, raising=False)
    monkeypatch.setattr(seed, "read_mnemonic_and_passphrase", lambda **kw: (ABANDON, ""))
    monkeypatch.setattr(seed.wallets, "resolve_wallet_password", lambda *a, **kw: "pw-123")

    for case_name, migration_type, initial_state, expected_fn, expected_pub in [
        (
            "missing_native_mirror",
            "ml-dsa-65",
            {"PqCommitmentOfH160": mldsa_commit},
            "migrate_h160_with_commitment",
            mldsa_pub,
        ),
        (
            "missing_commitment_links",
            "ml-dsa-65",
            {"PqCommitmentOfH160": mldsa_commit, "PqCommitmentOf": mldsa_commit},
            "migrate_h160_with_commitment",
            mldsa_pub,
        ),
        (
            "rotated_p384_one_sided",
            "p384-rolling",
            {"PqCommitmentOfH160": rotated_commit},
            "migrate_h160_with_commitment",
            bytes(rotated_p384.public_key),
        ),
        (
            "one_sided_direct_mldsa",
            "ml-dsa-65",
            {"PqKeyOfH160": {"scheme": "MlDsa65", "public": mldsa_pub}},
            "migrate_h160_with_commitment",
            mldsa_pub,
        ),
    ]:
        submitted = []

        class RepairSubstrate:
            def __init__(self, state, exp_fn, mig_type, calls):
                self.state = dict(state)
                self.exp_fn = exp_fn
                self.mig_type = mig_type
                self.calls = calls
                self.repaired = False

            async def genesis_hash(self):
                return genesis_hex

            async def get_chain_finalised_head(self):
                return "0x" + "11" * 32

            async def query(self, pallet, storage, args, block_hash=None):
                if storage == "EcFrozen":
                    return False
                if block_hash == "0x" + "ee" * 32:
                    if "PqKeyOfH160" in self.state:
                        if storage in ("PqKeyOfH160", "PqKeyOf"):
                            return {"scheme": "MlDsa65", "public": mldsa_pub}
                    else:
                        rec = rotated_commit if self.mig_type == "p384-rolling" else mldsa_commit
                        if storage in ("PqCommitmentOfH160", "PqCommitmentOf"):
                            return rec
                        if storage == "PqCommitmentAccountOfH160":
                            return mapped_ss58
                        if storage == "PqCommitmentH160OfAccount":
                            return EVM
                    return None
                return self.state.get(storage)

            async def compose_call(self, pallet, function, params):
                self.calls.append((pallet, function, params))
                self.repaired = True
                return SimpleNamespace(data=b"\x01")

            async def submit_extrinsic(self, extrinsic, **kwargs):
                return SimpleNamespace(
                    is_success=True, total_fee_amount=0, block_hash="0x" + "ee" * 32
                )

        sub = RepairSubstrate(initial_state, expected_fn, migration_type, submitted)
        out = SimpleNamespace(detail=Mock(), error=Mock())
        ctx = SimpleNamespace(
            output=out,
            wallet_path=str(tmp_path / f"wallets_{case_name}"),
            confirm=Mock(),
            dry_run=False,
            run=lambda cb, s=sub: asyncio.run(
                cb(SimpleNamespace(_substrate=SimpleNamespace(raw=s)))
            ),
        )
        seed.migrate_seed(
            ctx,
            kind="evm",
            address=EVM,
            derivation_path="m/44'/60'/0'/0/0",
            pq_wallet_name=f"pq_{case_name}",
            mnemonic_stdin=True,
            migration_type=migration_type,
        )
        assert len(submitted) == 1, case_name
        assert submitted[0][1] == expected_fn, case_name
        assert proven_publics[-1] == expected_pub, case_name
        if case_name == "one_sided_direct_mldsa":
            assert set(submitted[0][2]) == {"address", "commitment", "proof"}
            assert submitted[0][2]["commitment"] == {
                "alg": "MlDsa65",
                "hash": bytes.fromhex(mldsa_commit["hash"][2:]),
            }
        if migration_type == "p384-rolling":
            assert submitted[0][2]["commitment"]["hash"] == bytes(rotated_p384.commitment)
        assert out.detail.call_args.args[0] == "PQ seed migration complete", case_name

    # 3. Offline `submit_proof_package` must also repair missing commitment links instead of
    # short-circuiting as already complete.
    proof_file = tmp_path / "missing-links-proof.json"
    proof_file.write_text(
        json.dumps(
            {
                "version": 1,
                "kind": "evm",
                "address": EVM,
                "scheme": "ml-dsa-65",
                "genesis_hash": genesis_hex,
                "commitment": mldsa_commit,
                "proof": "0xabcd",
            }
        )
    )
    pkg_submitted = []

    class MissingLinkProofSubstrate:
        async def genesis_hash(self):
            return genesis_hex

        async def get_chain_finalised_head(self):
            return "0x" + "aa" * 32

        async def query(self, pallet, storage, args, block_hash=None):
            if block_hash == "0x" + "aa" * 32:
                if storage in ("PqCommitmentOfH160", "PqCommitmentOf"):
                    return mldsa_commit
                return None
            if block_hash == "0x" + "dd" * 32:
                if storage in ("PqCommitmentOfH160", "PqCommitmentOf"):
                    return mldsa_commit
                if storage == "PqCommitmentAccountOfH160":
                    return mapped_ss58
                if storage == "PqCommitmentH160OfAccount":
                    return EVM
            return None

        async def compose_call(self, pallet, function, params):
            pkg_submitted.append((pallet, function, params))
            return SimpleNamespace(data=b"\x01")

        async def submit_extrinsic(self, extrinsic, **kwargs):
            return SimpleNamespace(is_success=True, total_fee_amount=0, block_hash="0x" + "dd" * 32)

    pkg_out = SimpleNamespace(detail=Mock(), error=Mock())
    pkg_ctx = SimpleNamespace(
        output=pkg_out,
        dry_run=False,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=MissingLinkProofSubstrate())))
        ),
    )
    seed.submit_proof_package(pkg_ctx, proof_path=proof_file, expected_kind="evm")
    assert len(pkg_submitted) == 1
    assert pkg_submitted[0][1] == "migrate_h160_with_commitment"
    assert pkg_out.detail.call_args.args[0] == "PQ seed migration complete"
