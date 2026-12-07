"""Off-curve rotating creation stays offline; on-curve wallet registration requires consent."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from typer.testing import CliRunner

from bittensor import Balance, Client, signing, wallets
from bittensor.cli import context
from bittensor.cli.commands import wallet as wallet_commands
from bittensor.cli.main import app
from bittensor.cli.output import Output
from bittensor.sp_core import CRYPTO_HASHED, Keypair, is_off_curve
from bittensor.wallet import Wallet
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.receiving import off_curve_seed, on_curve_seed

DEPOSIT = Balance.from_tao("0.73")
FINALIZED_HASH = "0x" + "ab" * 32
runner = CliRunner()


def keyfiles(wallet):
    return tuple(
        Path(keyfile.path)
        for keyfile in (
            wallet.coldkey_file,
            wallet.coldkeypub_file,
            wallet.hotkey_file,
            wallet.hotkeypub_file,
        )
    )


def snapshot(wallet):
    return {path: path.read_bytes() for path in keyfiles(wallet) if path.exists()}


def create_on_curve_wallet(
    path: Path,
    *,
    cold_crypto: int = CRYPTO_HASHED,
    hot_crypto: int = CRYPTO_HASHED,
    cold_off_curve: bool = False,
    hot_off_curve: bool = False,
) -> Wallet:
    wallet = Wallet("created", path=str(path))
    cold_seed = (
        off_curve_seed(51, cold_crypto) if cold_off_curve else on_curve_seed(51, cold_crypto)
    )
    hot_seed = off_curve_seed(52, hot_crypto) if hot_off_curve else on_curve_seed(52, hot_crypto)
    wallet.regenerate_coldkey(
        seed=cold_seed, crypto_type=cold_crypto, use_password=False, overwrite=True, suppress=True
    )
    wallet.regenerate_hotkey(seed=hot_seed, crypto_type=hot_crypto, overwrite=True, suppress=True)
    return wallet


@pytest.fixture
def creation(tmp_path, monkeypatch):
    path = tmp_path / "wallets"
    for variable, value in {
        "BT_WALLET_PATH": path,
        "BT_WALLET": "created",
        "BT_HOTKEY": "default",
        "BT_NETWORK": "local",
        "BTCLI_CONFIG": tmp_path / "config.json",
        "BTCLI_ADDRESSES_PATH": tmp_path / "addresses.json",
        "BTCLI_PROXIES_PATH": tmp_path / "proxies.json",
        "BTCLI_MULTISIGS_PATH": tmp_path / "multisigs.json",
        "BTCLI_MULTISIG_CACHE": tmp_path / "multisig-cache.json",
        "BTCLI_SUBNET_NAMES_CACHE": tmp_path / "subnets.json",
        "BTCLI_TOKEN_SYMBOLS_CACHE": tmp_path / "symbols.json",
    }.items():
        monkeypatch.setenv(variable, str(value))
    monkeypatch.setattr("typer.testing._NamedTextIOWrapper.isatty", lambda _: True)
    payer = wallets.create(
        name="payer", path=str(path), use_password=False, on_mnemonic=lambda *_: None
    )
    target = Wallet("created", path=str(path))
    chain = FakeSubstrate()
    chain.seed_default("System", "Account", {"data": {"free": 10**12, "frozen": 0}})
    monkeypatch.setattr(context, "Client", lambda network, **_: Client(network, substrate=chain))
    state = SimpleNamespace(
        path=path,
        payer=payer,
        target=target,
        chain=chain,
        events=[],
        registrations=[],
        mnemonics={},
        details=[],
        error=None,
    )

    async def quote(_client, kinds):
        state.events.append(("quote", tuple(kinds)))
        return DEPOSIT

    state.quote = AsyncMock(side_effect=quote)
    monkeypatch.setattr(wallet_commands, "registration_deposit_for_types", state.quote)

    async def register(_client, wallet, **options):
        state.events.append(("register",))
        state.registrations.append((wallet, options))
        if state.error is not None:
            raise state.error
        roles = {role: getattr(wallet, role + "pub").ss58_address for role in options["roles"]}
        return SimpleNamespace(
            roles=roles, accounts=tuple(roles.values()), finalized_block_hash=FINALIZED_HASH
        )

    monkeypatch.setattr(Client, "register_wallet", register, raising=False)
    sign = signing.signing_keypair

    def unlock(wallet, role, **options):
        state.events.append(("unlock", wallet.name))
        return sign(wallet, role, **options)

    monkeypatch.setattr(signing, "signing_keypair", unlock)
    render_mnemonic = Output.mnemonic

    def mnemonic(output, role, phrase):
        state.events.append(("mnemonic", role))
        state.mnemonics[role] = phrase
        render_mnemonic(output, role, phrase)

    monkeypatch.setattr(Output, "mnemonic", mnemonic)
    render_detail = Output.wallet_detail

    def detail(output, title, fields, *args, **kwargs):
        state.details.append(dict(fields))
        return render_detail(output, title, fields, *args, **kwargs)

    monkeypatch.setattr(Output, "wallet_detail", detail)
    return state


def invoke(command="create", *extra, answer="y\n", global_options=(), payer="payer"):
    args = [
        *global_options,
        "--network",
        "local",
        "--wallet",
        "created",
        "--wallet-hotkey",
        "default",
        "wallet",
        command,
    ]
    if command != "register":
        args += ["--type", "hashed"]
    if command in {"create", "new-coldkey"}:
        args += ["--no-password"]
    if payer is not None:
        args += ["--registration-payer", payer]
    return runner.invoke(app, [*args, *extra], input=answer)


def forbid_generation(monkeypatch):
    def fail(*_args, **_kwargs):
        pytest.fail("wallet keys must not be generated during registration")

    monkeypatch.setattr(Wallet, "create_new_coldkey", fail)
    monkeypatch.setattr(Wallet, "create_new_hotkey", fail)


@pytest.mark.parametrize(
    "command,roles",
    [("create", ("coldkey", "hotkey")), ("new-coldkey", ("coldkey",)), ("new-hotkey", ("hotkey",))],
)
def test_new_hashed_creation_generates_off_curve_keys_without_registration(
    creation, monkeypatch, command, roles
):
    def no_client(*_args, **_kwargs):
        pytest.fail("off-curve rotating key creation must not contact the chain")

    monkeypatch.setattr(context, "Client", no_client)
    result = invoke(command, payer=None)
    assert result.exit_code == 0, result.output
    assert not creation.registrations
    creation.quote.assert_not_awaited()
    wallet = creation.target
    for role in roles:
        public = getattr(wallet, role + "pub")
        private = getattr(wallet, role)
        assert is_off_curve(public)
        assert not wallets.requires_upfront_registration(public)
        recovered = Keypair.create_from_mnemonic(creation.mnemonics[role], private.crypto_type)
        assert public.ss58_address == private.ss58_address == recovered.ss58_address
    assert not creation.chain.submissions


@pytest.mark.parametrize(
    "command,roles",
    [("create", ("coldkey", "hotkey")), ("new-coldkey", ("coldkey",)), ("new-hotkey", ("hotkey",))],
)
def test_on_curve_flag_generates_on_curve_rotating_keys_and_registers(creation, command, roles):
    result = invoke(command, "--on-curve")
    assert result.exit_code == 0, result.output
    assert len(creation.registrations) == 1
    wallet = creation.target
    for role in roles:
        public = getattr(wallet, role + "pub")
        assert not is_off_curve(public)
        assert wallets.requires_upfront_registration(public)
        prefix = f"{role}_" if command == "create" else ""
        assert creation.details[-1][prefix + "registration"] == "registered"


@pytest.mark.parametrize(
    "key_option,roles",
    [("both", ("coldkey", "hotkey")), ("coldkey", ("coldkey",)), ("hotkey", ("hotkey",))],
)
def test_yes_registers_exact_on_curve_roles_with_approved_live_deposit(
    creation, monkeypatch, key_option, roles
):
    wallet = create_on_curve_wallet(creation.path)
    forbid_generation(monkeypatch)
    result = invoke("register", "--key", key_option)
    assert result.exit_code == 0, result.output
    assert "0.73" in result.output
    assert creation.payer.coldkeypub.ss58_address in "".join(result.output.split())
    assert len(creation.registrations) == 1
    registered_wallet, options = creation.registrations[0]
    assert options["roles"] == roles
    assert options["payer"].ss58_address == creation.payer.coldkeypub.ss58_address
    assert options["max_registration_deposit"] == DEPOSIT
    assert creation.events == [
        ("quote", (wallets.CRYPTO_HASHED,) * len(roles)),
        ("unlock", "payer"),
        ("register",),
    ]
    for role in roles:
        public = getattr(registered_wallet, role + "pub")
        assert public.ss58_address == getattr(wallet, role + "pub").ss58_address
        assert creation.details[-1][role + "_registration"] == "registered"
        assert creation.details[-1][role + "_registration_block_hash"] == FINALIZED_HASH
    assert not creation.chain.submissions


@pytest.mark.parametrize(
    "cold_crypto,hot_crypto,cold_off_curve,hot_off_curve,roles",
    [
        (wallets.CRYPTO_HASHED, wallets.CRYPTO_SR25519, False, False, ("coldkey",)),
        (wallets.CRYPTO_SR25519, wallets.CRYPTO_HASHED, False, False, ("hotkey",)),
        (wallets.CRYPTO_HASHED, wallets.CRYPTO_SR25519, True, False, ("coldkey",)),
        (wallets.CRYPTO_SR25519, wallets.CRYPTO_HASHED, False, True, ("hotkey",)),
    ],
)
def test_mixed_wallet_register_targets_all_rotating_keys(
    creation, cold_crypto, hot_crypto, cold_off_curve, hot_off_curve, roles
):
    create_on_curve_wallet(
        creation.path,
        cold_crypto=cold_crypto,
        hot_crypto=hot_crypto,
        cold_off_curve=cold_off_curve,
        hot_off_curve=hot_off_curve,
    )
    result = invoke("register", "--key", "both")
    assert result.exit_code == 0, result.output
    wallet, options = creation.registrations[0]
    assert options["roles"] == roles
    assert creation.events[0] == ("quote", (wallets.CRYPTO_HASHED,))
    assert wallets.requires_registration(wallet.coldkeypub) is ("coldkey" in roles)
    assert wallets.requires_registration(wallet.hotkeypub) is ("hotkey" in roles)


def test_register_command_registers_off_curve_rotating_keys_and_skips_classical(
    creation, monkeypatch
):
    # Finding #12: Explicit `wallet register` must register off-curve rotating keys
    # (for older chains or operators registering upfront).
    create_on_curve_wallet(creation.path, cold_off_curve=True, hot_off_curve=True)
    forbid_generation(monkeypatch)
    result = invoke("register", "--key", "both")
    assert result.exit_code == 0, result.output
    assert len(creation.registrations) == 1
    assert creation.registrations[0][1]["roles"] == ("coldkey", "hotkey")

    # Classical keys do not require registration and are skipped.
    creation.registrations.clear()
    creation.quote.reset_mock()
    create_on_curve_wallet(
        creation.path,
        cold_crypto=wallets.CRYPTO_SR25519,
        hot_crypto=wallets.CRYPTO_SR25519,
        cold_off_curve=False,
        hot_off_curve=False,
    )
    classical_res = invoke("register", "--key", "both", payer=None)
    assert classical_res.exit_code == 0, classical_res.output
    assert "do not require" in classical_res.output
    creation.quote.assert_not_awaited()
    assert not creation.registrations


@pytest.mark.parametrize(
    "command",
    ["create", "new-coldkey", "new-hotkey"],
)
@pytest.mark.parametrize("answer", ["n\n", "\n", ""])
def test_creation_decline_empty_and_eof_preserve_existing_keys_with_overwrite(
    creation, monkeypatch, command, answer
):
    # Finding #2: Declining upfront registration on creation commands with `--on-curve --overwrite`
    # must NEVER generate or overwrite existing coldkey/hotkey files.
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    forbid_generation(monkeypatch)
    result = invoke(
        command,
        "--on-curve",
        "--overwrite",
        answer=answer,
        global_options=("--yes",),
    )
    assert result.exit_code != 0, result.output
    assert "Cancelled" in result.output
    assert snapshot(existing) == before
    assert [event[0] for event in creation.events] == ["quote"]
    assert not creation.registrations
    assert not creation.chain.submissions


@pytest.mark.parametrize("command", ["create", "new-coldkey", "new-hotkey"])
@pytest.mark.parametrize("mode", ["json", "noninteractive", "quiet"])
def test_creation_noninteractive_modes_preserve_existing_keys_with_overwrite(
    creation, monkeypatch, command, mode
):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    forbid_generation(monkeypatch)
    extra = ("--yes",)
    if mode == "noninteractive":
        monkeypatch.setattr("typer.testing._NamedTextIOWrapper.isatty", lambda _: False)
    else:
        extra += ("--" + mode,)
    result = invoke(command, "--on-curve", "--overwrite", global_options=extra)
    assert result.exit_code != 0, result.output
    assert "explicit y/n" in result.output
    assert snapshot(existing) == before
    creation.quote.assert_not_awaited()
    assert not creation.registrations


@pytest.mark.parametrize("command", ["create", "new-coldkey", "new-hotkey"])
def test_creation_dry_run_and_disabled_chain_and_payer_mismatch_preserve_existing_keys(
    creation, monkeypatch, command
):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    forbid_generation(monkeypatch)

    # Dry-run refuses before quote, unlock, or key generation.
    dry = invoke(command, "--on-curve", "--overwrite", global_options=("--dry-run", "--yes"))
    assert dry.exit_code != 0, dry.output
    assert "--dry-run is not supported" in dry.output
    assert snapshot(existing) == before
    creation.quote.assert_not_awaited()

    # Disabled chain stops before unlock or key generation.
    creation.quote.side_effect = ValueError("account registration is not enabled on this chain")
    disabled = invoke(command, "--on-curve", "--overwrite")
    assert disabled.exit_code != 0, disabled.output
    assert "not enabled" in disabled.output
    assert snapshot(existing) == before
    assert not creation.registrations

    # Payer identity mismatch stops before key generation.
    async def ok_quote(_client, kinds):
        creation.events.append(("quote", tuple(kinds)))
        return DEPOSIT

    creation.quote.side_effect = ok_quote
    wrong_private = Keypair.create_from_seed(bytes([83]) * 32, wallets.CRYPTO_SR25519)
    monkeypatch.setattr(signing, "signing_keypair", lambda *_args, **_kwargs: wrong_private)
    mismatch = invoke(command, "--on-curve", "--overwrite")
    assert mismatch.exit_code != 0, mismatch.output
    assert "does not match" in mismatch.output
    assert snapshot(existing) == before
    assert not creation.registrations


@pytest.mark.parametrize(
    "hotkey_option,expected_hotkey",
    [
        ([], wallets.CRYPTO_HASHED),
        (["--hotkey-crypto-type", "sr25519", "--hotkey-type", "standard"], wallets.CRYPTO_SR25519),
    ],
)
def test_cli_type_creates_wallet_and_public_descriptors(creation, hotkey_option, expected_hotkey):
    result = invoke("create", *hotkey_option, global_options=("--yes",), payer=None)
    assert result.exit_code == 0, result.output
    wallet = creation.target
    assert wallet.coldkeypub.crypto_type == wallets.CRYPTO_HASHED
    assert is_off_curve(wallet.coldkeypub)
    assert wallet.hotkeypub.crypto_type == expected_hotkey
    assert not creation.registrations
    assert "tao_" in result.output
    assert wallet.coldkeypub.ss58_address in result.output
    assert result.output.index("tao_") < result.output.index(wallet.coldkeypub.ss58_address)
    assert "Account ID (SS58)" in result.output
    assert "Use the receiving address for transactions" in result.output
    assert "explorers display the same account as SS58" in result.output


@pytest.mark.parametrize("key_option", ["both", "coldkey", "hotkey"])
@pytest.mark.parametrize("answer", ["n\n", "\n", ""])
def test_decline_empty_and_eof_preserve_keys_before_unlock_or_submission(
    creation, monkeypatch, key_option, answer
):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    forbid_generation(monkeypatch)
    result = invoke("register", "--key", key_option, answer=answer, global_options=("--yes",))
    assert result.exit_code != 0, result.output
    assert "Cancelled" in result.output
    assert snapshot(existing) == before
    assert [event[0] for event in creation.events] == ["quote"]
    assert not creation.registrations
    assert not creation.chain.submissions


@pytest.mark.parametrize("mode", ["json", "noninteractive", "quiet"])
def test_noninteractive_modes_cannot_bypass_specific_consent(creation, monkeypatch, mode):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    forbid_generation(monkeypatch)
    extra = ("--yes",)
    if mode == "noninteractive":
        monkeypatch.setattr("typer.testing._NamedTextIOWrapper.isatty", lambda _: False)
    else:
        extra += ("--" + mode,)
    result = invoke("register", global_options=extra)
    assert result.exit_code != 0, result.output
    assert "explicit y/n" in result.output
    assert snapshot(existing) == before
    creation.quote.assert_not_awaited()
    assert not creation.registrations


def test_disabled_chain_quote_stops_before_unlock_or_submission(creation, monkeypatch):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    creation.quote.side_effect = ValueError("account registration is not enabled on this chain")
    forbid_generation(monkeypatch)
    result = invoke("register")
    assert result.exit_code != 0, result.output
    assert "not enabled" in result.output
    assert snapshot(existing) == before
    assert not creation.events
    assert not creation.registrations


def test_dry_run_refuses_before_quote_or_unlock(creation, monkeypatch):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    forbid_generation(monkeypatch)
    result = invoke("register", global_options=("--dry-run", "--yes"))
    assert result.exit_code != 0, result.output
    assert "--dry-run is not supported" in result.output
    creation.quote.assert_not_awaited()
    assert not creation.events
    assert snapshot(existing) == before


def test_payer_identity_mismatch_prevents_registration_after_consent(creation, monkeypatch):
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    previous = snapshot(creation.payer)
    wrong_private = Keypair.create_from_seed(bytes([83]) * 32, wallets.CRYPTO_SR25519)
    monkeypatch.setattr(signing, "signing_keypair", lambda *_args, **_kwargs: wrong_private)
    forbid_generation(monkeypatch)
    result = invoke("register")
    assert result.exit_code != 0, result.output
    assert "does not match" in result.output
    assert snapshot(creation.payer) == previous
    assert snapshot(existing) == before
    assert not creation.registrations


def test_register_hotkey_can_use_its_existing_coldkey_as_payer(creation):
    existing = create_on_curve_wallet(
        creation.path, cold_crypto=wallets.CRYPTO_SR25519, hot_crypto=wallets.CRYPTO_HASHED
    )
    before = snapshot(existing)
    result = invoke("register", "--key", "hotkey", payer=None)
    assert result.exit_code == 0, result.output
    _, options = creation.registrations[0]
    assert options["payer"].ss58_address == existing.coldkeypub.ss58_address
    assert options["roles"] == ("hotkey",)
    assert all(path.read_bytes() == content for path, content in before.items())


@pytest.mark.parametrize("scheme", ["sr", "ed", "ms", "falcon512", "falcon1024"])
def test_standard_and_fixed_pq_creation_remains_offline(creation, monkeypatch, scheme):
    def no_client(*_args, **_kwargs):
        pytest.fail("standard key creation must not contact the chain")

    monkeypatch.setattr(context, "Client", no_client)
    result = runner.invoke(
        app, ["--yes", "--json", "wallet", "create", "--crypto-type", scheme, "--no-password"]
    )
    assert result.exit_code == 0, result.output
    assert len(snapshot(creation.target)) == 4
    creation.quote.assert_not_awaited()
    assert not creation.registrations


def test_failed_registration_preserves_keys_and_retry_reuses_them(creation, monkeypatch):
    existing = create_on_curve_wallet(creation.path)
    saved = snapshot(existing)
    creation.error = ValueError("MEV Shield unavailable")
    forbid_generation(monkeypatch)
    result = invoke("register", "--key", "both")
    assert result.exit_code != 0, result.output
    assert "key files are saved" in result.output
    assert "wallet register" in result.output
    assert snapshot(existing) == saved

    creation.error = None
    retried = invoke("register", "--key", "both")
    assert retried.exit_code == 0, retried.output
    assert snapshot(existing) == saved
    original, retried_wallet = (item[0] for item in creation.registrations)
    for role in ("coldkey", "hotkey"):
        assert (
            getattr(original, role + "pub").ss58_address
            == getattr(retried_wallet, role + "pub").ss58_address
        )


def test_new_hotkey_handles_value_error_and_verify_accepts_mldsa65_aliases(creation, monkeypatch):
    res = runner.invoke(
        app,
        [
            "--yes",
            "--wallet",
            "hk-err",
            "--wallet-hotkey",
            "default",
            "--wallet-path",
            str(creation.path),
            "wallet",
            "new-hotkey",
            "--crypto-type",
            "mldsa65",
            "--n-words",
            "12",
        ],
    )
    assert res.exit_code == 1
    assert "Traceback" not in res.output
    assert "24-word" in res.output

    fixed_kp = Keypair.create_from_mnemonic(
        Keypair.generate_mnemonic(24), wallets.CRYPTO_MLDSA65_FIXED
    )
    seen_trusted: list[int | None] = []
    real_verify = wallets.verify_message

    def _capture_verify(msg, sig, ss58_addr, trusted=None):
        seen_trusted.append(trusted)
        return real_verify(msg, sig, ss58_addr, trusted)

    monkeypatch.setattr(wallets, "verify_message", _capture_verify)
    for alias in ("mldsa65", "ml-dsa-65", "mldsa"):
        recv_res = runner.invoke(
            app,
            [
                "wallet",
                "verify",
                "--message",
                "hello",
                "--signature",
                "0x" + "00" * 64,
                "--crypto-type",
                alias,
                "--ss58",
                fixed_kp.hashed_receiving_address(),
            ],
        )
        assert "Traceback" not in recv_res.output
        assert recv_res.exit_code == 1
        assert seen_trusted[-1] == wallets.CRYPTO_MLDSA65_FIXED


@pytest.mark.parametrize(
    "scheme,expected_crypto",
    [
        ("ms", wallets.CRYPTO_MLDSA65_FIXED),
        ("falcon512", wallets.CRYPTO_FALCON512),
        ("falcon1024", wallets.CRYPTO_FALCON1024),
    ],
)
def test_on_curve_fixed_pq_creation_prompts_and_registers_upfront(
    creation, scheme, expected_crypto
):
    def invoke_fixed(*extra, answer="y\n"):
        return runner.invoke(
            app,
            [
                "--network",
                "local",
                "--wallet",
                "created",
                "--wallet-hotkey",
                "default",
                "wallet",
                "create",
                "--no-password",
                "--registration-payer",
                "payer",
                *extra,
            ],
            input=answer,
        )

    # Finding #2: Cancelling `--on-curve --overwrite` must leave pre-existing keyfiles untouched.
    existing = create_on_curve_wallet(creation.path)
    before = snapshot(existing)
    denied = invoke_fixed(
        "--crypto-type",
        scheme,
        "--on-curve",
        "--overwrite",
        answer="n",
    )
    assert denied.exit_code != 0, denied.output
    assert "Cancelled" in denied.output
    assert snapshot(existing) == before
    assert not creation.registrations

    res = invoke_fixed(
        "--crypto-type",
        scheme,
        "--on-curve",
        "--overwrite",
    )
    assert res.exit_code == 0, res.output
    # Finding #14: On-curve fixed PQ creation prints `--on-curve` in the recovery hint
    # and outputs a descriptor-bearing `tao_...` receiving address.
    assert "--on-curve" in res.output
    assert "tao_" in res.output
    wallet = creation.target
    assert wallet.coldkeypub.crypto_type == expected_crypto
    assert not is_off_curve(wallet.coldkeypub)
    assert wallets.requires_upfront_registration(wallet.coldkeypub)
    assert wallet.coldkeypub.hashed_receiving_address().startswith("tao_")
    assert ("quote", (expected_crypto, expected_crypto)) in creation.events
    assert creation.events.index(
        ("quote", (expected_crypto, expected_crypto))
    ) < creation.events.index(("register",))
    assert creation.registrations
    assert creation.details[-1]["coldkey_registration"] == "registered"


def test_cli_wallet_create_on_curve_quotes_unregistered_off_curve_rotating_payer(creation):
    """btcli wallet create --on-curve quotes an unregistered off-curve rotating payer deposit."""
    from bittensor.sp_core import CRYPTO_MLDSA65
    from tests.harness.receiving import off_curve_seed

    creation.chain.seed_constant("HashedAccounts", "OffCurveAutoRegister", True)
    off_payer = Wallet(name="off_payer", path=str(creation.path))
    off_payer.regenerate_coldkey(
        seed=off_curve_seed(91, CRYPTO_MLDSA65),
        crypto_type=CRYPTO_MLDSA65,
        use_password=False,
        overwrite=True,
        suppress=True,
    )
    res = invoke(
        "create",
        "--crypto-type",
        "mldsa65",
        "--type",
        "hashed",
        "--on-curve",
        payer="off_payer",
    )
    assert res.exit_code == 0, res.output
    assert "one-time first-spend registration deposit" in " ".join(res.output.split())
    assert ("quote", (CRYPTO_MLDSA65, CRYPTO_MLDSA65, CRYPTO_MLDSA65)) in creation.events
    assert creation.registrations


@pytest.mark.parametrize("subcommand", ["create", "new-coldkey", "new-hotkey"])
def test_cli_wallet_creation_dry_run_overwrite_preserves_existing_keys(creation, subcommand):
    """High #6: --dry-run --overwrite exits without touching existing coldkey/hotkey files."""
    existing = Wallet(name="created", path=str(creation.path))
    existing.create_new_coldkey(use_password=False, overwrite=True, suppress=True)
    existing.create_new_hotkey(use_password=False, overwrite=True, suppress=True)
    orig_cold = existing.coldkeypub.ss58_address
    orig_hot = existing.hotkey.ss58_address

    res = invoke(
        subcommand,
        "--overwrite",
        "--crypto-type",
        "mldsa65",
        global_options=("--dry-run",),
        payer=None,
    )
    assert res.exit_code != 0, res.output
    assert "--dry-run is not supported" in res.output
    reloaded = Wallet(name="created", path=str(creation.path))
    assert reloaded.coldkeypub.ss58_address == orig_cold
    assert reloaded.hotkey.ss58_address == orig_hot


@pytest.mark.parametrize(
    "subcommand,extra",
    [
        ("regen-coldkey", ("--seed", "0x" + "11" * 32, "--no-password")),
        ("regen-hotkey", ("--seed", "0x" + "22" * 32)),
        (
            "regen-coldkeypub",
            (
                "--address",
                "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
                "--public-key",
                "0x" + "33" * 32,
            ),
        ),
        (
            "regen-hotkeypub",
            (
                "--address",
                "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
                "--public-key",
                "0x" + "44" * 32,
            ),
        ),
    ],
)
def test_cli_wallet_regeneration_dry_run_overwrite_preserves_existing_keys(
    creation, subcommand, extra
):
    """--dry-run --overwrite exits without modifying existing coldkey/hotkey on regen commands."""
    existing = Wallet(name="created", path=str(creation.path))
    existing.create_new_coldkey(use_password=False, overwrite=True, suppress=True)
    existing.create_new_hotkey(use_password=False, overwrite=True, suppress=True)
    orig_cold = existing.coldkeypub.ss58_address
    orig_hot = existing.hotkey.ss58_address

    res = runner.invoke(
        app,
        [
            "--dry-run",
            "--network",
            "local",
            "--wallet",
            "created",
            "--wallet-hotkey",
            "default",
            "wallet",
            subcommand,
            "--overwrite",
            *extra,
        ],
    )
    assert res.exit_code != 0, res.output
    assert "--dry-run is not supported" in res.output
    reloaded = Wallet(name="created", path=str(creation.path))
    assert reloaded.coldkeypub.ss58_address == orig_cold
    assert reloaded.hotkey.ss58_address == orig_hot
