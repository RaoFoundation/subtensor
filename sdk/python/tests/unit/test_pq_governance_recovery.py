"""Unit tests for root-only PQ governance recovery SDK helpers and `btcli wallet recover-pq`."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import bittensor_core
import pytest
import typer
from typer.testing import CliRunner

from bittensor import pq_migration as pq
from bittensor import seed_migration as seed
from bittensor.cli.commands import wallet as wallet_commands
from bittensor.cli.commands.evm import pq as evm_pq
from bittensor.cli.main import app
from bittensor.sp_core import ss58_encode
from bittensor.wallet import Wallet


def test_parse_recovery_target_and_validate_pq_public_key():
    native_bytes = bytes([0x11]) * 32
    native_ss58 = ss58_encode(native_bytes, 42)
    kind, variant, raw, display = pq.parse_recovery_target(native_ss58)
    assert kind == "Native"
    assert variant == {"Native": native_bytes}
    assert raw == native_bytes
    assert display == native_ss58

    h160_bytes = bytes([0xAB]) * 20
    h160_hex = "0x" + h160_bytes.hex()
    kind, variant, raw, display = pq.parse_recovery_target(h160_hex.upper())
    assert kind == "H160"
    assert variant == {"H160": h160_bytes}
    assert raw == h160_bytes
    assert display == h160_hex

    with pytest.raises(ValueError, match="zero"):
        pq.parse_recovery_target("0x" + "00" * 20)
    with pytest.raises(ValueError, match="zero"):
        pq.parse_recovery_target(ss58_encode(bytes(32), 42))
    with pytest.raises(ValueError, match="valid SS58"):
        pq.parse_recovery_target("not-an-address")

    ml_pub = bytes([0x22]) * 1952
    assert pq.validate_pq_public_key("ml-dsa-65", "0x" + ml_pub.hex()) == (
        "ml-dsa-65",
        "MlDsa65",
        ml_pub,
    )
    slh_pub = bytes([0x33]) * 32
    assert pq.validate_pq_public_key("SlhDsaShake128s", slh_pub) == (
        "slh-dsa-shake-128s",
        "SlhDsaShake128s",
        slh_pub,
    )
    with pytest.raises(ValueError, match="1952"):
        pq.validate_pq_public_key("ml-dsa-65", bytes([1]) * 1951)
    with pytest.raises(ValueError, match="32"):
        pq.validate_pq_public_key("slh-dsa-shake-128s", bytes([1]) * 31)
    with pytest.raises(ValueError, match="unsupported"):
        pq.validate_pq_public_key("p384-rolling", bytes([1]) * 49)

    call = pq.build_governance_recover_call(h160_hex, "ml-dsa-65", ml_pub)
    assert call.module == "PqKeys"
    assert call.function == "governance_recover"
    assert call.params == {
        "target": {"H160": h160_bytes},
        "scheme": "MlDsa65",
        "pq_public": ml_pub,
    }


def test_recover_pq_cli_help_and_argument_validation(tmp_path):
    help_res = CliRunner().invoke(app, ["wallet", "recover-pq", "--help"])
    assert help_res.exit_code == 0, help_res.output
    assert "--target" in help_res.output
    assert "--pq-public" in help_res.output
    assert "--prepare-only" in help_res.output

    h160 = "0x" + "5a" * 20
    # Missing key source.
    res = CliRunner().invoke(app, ["wallet", "recover-pq", "--target", h160])
    assert res.exit_code == 2
    assert "--pq-public" in res.output

    # Both --pq-public and --pq-wallet-name.
    res = CliRunner().invoke(
        app,
        [
            "wallet",
            "recover-pq",
            "--target",
            h160,
            "--pq-public",
            "0x" + "11" * 1952,
            "--pq-wallet-name",
            "rec",
        ],
    )
    assert res.exit_code == 2

    # --prepare-only without --generate-pq.
    res = CliRunner().invoke(
        app,
        [
            "--wallet-path",
            str(tmp_path),
            "wallet",
            "recover-pq",
            "--target",
            h160,
            "--pq-wallet-name",
            "rec",
            "--prepare-only",
        ],
    )
    assert res.exit_code == 2

    # Refuses overwriting an existing wallet with --generate-pq.
    existing = Wallet("existing_rec", path=str(tmp_path))
    existing.regenerate_coldkey(
        seed=bytes([9]) * 32, use_password=False, suppress=True, overwrite=True
    )
    res = CliRunner().invoke(
        app,
        [
            "--wallet-path",
            str(tmp_path),
            "wallet",
            "recover-pq",
            "--target",
            h160,
            "--pq-wallet-name",
            "existing_rec",
            "--generate-pq",
            "--prepare-only",
        ],
    )
    assert res.exit_code == 2
    assert "refusing to overwrite" in res.output


def test_recover_pq_prepare_only_for_safe_and_evm_alias_and_native(tmp_path, monkeypatch):
    alias_owner_bytes = bytes([0x44] * 20 + [0x99] * 12)
    alias_owner_ss58 = ss58_encode(alias_owner_bytes, 42)
    alias_h160 = "0x" + "44" * 20
    safe_h160 = "0x" + "55" * 20
    safe_mapped = ss58_encode(
        bytes(bittensor_core.evm_mapped_account(bytes.fromhex(safe_h160[2:])))
    )

    class AliasSubstrate:
        async def query(self, pallet, storage, args):
            if (pallet, storage) == ("HashedAccounts", "EvmAliases"):
                if args == [alias_h160]:
                    return alias_owner_ss58
                return None
            return None

    output = SimpleNamespace(
        detail=Mock(), error=Mock(), alert=Mock(), message=Mock(), json_mode=True
    )
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        dry_run=False,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        output=output,
        run=lambda cb: asyncio.run(
            cb(SimpleNamespace(_substrate=SimpleNamespace(raw=AliasSubstrate())))
        ),
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _ctx: app_ctx)
    monkeypatch.setattr(wallet_commands.wallets, "resolve_wallet_password", lambda *a, **k: "pw123")

    # 1. Online EvmAlias prepare-only (ML-DSA-65).
    wallet_commands.recover_pq(
        SimpleNamespace(obj=app_ctx),
        target=alias_h160,
        migration_type="ml-dsa-65",
        pq_public=None,
        pq_wallet_name="alias_pq",
        generate_pq=True,
        prepare_only=True,
        mapped_ss58_override=None,
    )
    fields = output.detail.call_args.args[1]
    assert fields["target"] == alias_h160
    assert fields["target_kind"] == "H160"
    assert fields["mapped_ss58"] == alias_owner_ss58
    assert fields["evm_alias"] is True
    assert fields["scheme"] == "ml-dsa-65"
    assert len(bytes.fromhex(fields["pq_public"][2:])) == 1952
    assert "btcli wallet recover-pq --target" in fields["governance_command"]
    assert fields["mnemonic"]

    # Saved EvmAlias wallet works with `_public_pq_evm_wallet` AND `_authorized_wallet`.
    saved_wallet, saved_mapped, saved_h160 = evm_pq._public_pq_evm_wallet(app_ctx, "alias_pq")
    assert saved_mapped == alias_owner_bytes
    assert saved_h160 == alias_h160
    meta = json.loads(Path(saved_wallet.coldkeypub_file.path).read_text())
    assert meta["h160"] == alias_h160
    assert meta["evmAlias"] is True

    alias_pub = bytes.fromhex(fields["pq_public"][2:])

    class AuthorizedAliasClient:
        async def query(self, storage, args=None):
            if storage == ("HashedAccounts", "EvmAliases"):
                return alias_owner_ss58
            if storage in (("PqKeys", "PqCommitmentOfH160"), ("PqKeys", "PqCommitmentOf")):
                return None
            if storage in (("PqKeys", "PqKeyOfH160"), ("PqKeys", "PqKeyOf")):
                return {"scheme": "MlDsa65", "public": alias_pub}
            raise AssertionError(storage)

    monkeypatch.setattr(evm_pq, "_password", lambda *a, **k: "pw123")
    signer, auth_mapped, auth_h160 = asyncio.run(
        evm_pq._authorized_wallet(AuthorizedAliasClient(), app_ctx, "alias_pq", False)
    )
    assert auth_mapped == alias_owner_bytes
    assert auth_h160 == alias_h160
    assert signer.pq_public_key == alias_pub

    # Mismatched on-chain EvmAliases owner must fail closed.
    class WrongAliasClient(AuthorizedAliasClient):
        async def query(self, storage, args=None):
            if storage == ("HashedAccounts", "EvmAliases"):
                return None
            return await super().query(storage, args)

    with pytest.raises(ValueError, match="EvmAliases"):
        asyncio.run(evm_pq._authorized_wallet(WrongAliasClient(), app_ctx, "alias_pq", False))

    # 2. Offline Safe prepare-only (SLH-DSA-SHAKE-128s) using --mapped-ss58.
    wallet_commands.recover_pq(
        SimpleNamespace(obj=app_ctx),
        target=safe_h160,
        migration_type="slh-dsa-shake-128s",
        pq_public=None,
        pq_wallet_name="safe_slh",
        generate_pq=True,
        prepare_only=True,
        mapped_ss58_override=safe_mapped,
    )
    safe_fields = output.detail.call_args.args[1]
    assert safe_fields["mapped_ss58"] == safe_mapped
    assert safe_fields["evm_alias"] is False
    assert safe_fields["scheme"] == "slh-dsa-shake-128s"
    assert len(bytes.fromhex(safe_fields["pq_public"][2:])) == 32


def test_recover_pq_sudo_submission_for_safe_and_evm_alias_and_non_sudo_rejection(
    tmp_path, monkeypatch
):
    sudo_wallet = Wallet("sudo_w", path=str(tmp_path))
    sudo_wallet.regenerate_coldkey(
        seed=bytes([1]) * 32, use_password=False, suppress=True, overwrite=True
    )
    sudo_ss58 = sudo_wallet.coldkeypub.ss58_address

    safe_h160 = "0x" + "5a" * 20
    safe_mapped = ss58_encode(
        bytes(bittensor_core.evm_mapped_account(bytes.fromhex(safe_h160[2:])))
    )
    key = bittensor_core.PqMigrationKeypair.from_pq_seed(bytes([0x77]) * 32)
    pub_bytes = bytes(key.public_key)
    pub_hex = "0x" + pub_bytes.hex()

    submitted_calls = []

    class FakeClient:
        def __init__(self, *, sudo_key: str):
            self.sudo_key = sudo_key
            self.pq_key_of: dict[str, dict] = {}
            self.pq_key_of_h160: dict[str, dict] = {}
            self._substrate = SimpleNamespace(raw=self._raw())

        def _raw(self):
            class Raw:
                async def query(self, pallet, storage, args):
                    if (pallet, storage) == ("HashedAccounts", "EvmAliases"):
                        return None
                    if (pallet, storage) == ("EVM", "AccountCodes"):
                        return "0x60006000f3"
                    return None

            return Raw()

        async def query(self, spec, args=None, *, block_hash=None):
            pallet = spec.pallet if hasattr(spec, "pallet") else spec[0]
            name = spec.name if hasattr(spec, "name") else spec[1]
            if (pallet, name) == ("Sudo", "Key"):
                return self.sudo_key
            if (pallet, name) == ("PqKeys", "EcFrozen"):
                return True
            if (pallet, name) == ("PqKeys", "PqKeyOf"):
                return self.pq_key_of.get(args[0])
            if (pallet, name) == ("PqKeys", "PqKeyOfH160"):
                return self.pq_key_of_h160.get(args[0])
            return None

        async def compose(self, call):
            return SimpleNamespace(call=call, data=b"\x22\x0e")

        async def submit_call(self, call, signer, **kwargs):
            submitted_calls.append((call, kwargs))
            self.pq_key_of[safe_mapped] = {"scheme": "MlDsa65", "public": pub_bytes}
            self.pq_key_of_h160[safe_h160] = {"scheme": "MlDsa65", "public": pub_bytes}
            return SimpleNamespace(block_hash="0x" + "cc" * 32, raise_for_failure=lambda: None)

    output = SimpleNamespace(
        detail=Mock(), error=Mock(), alert=Mock(), message=Mock(), json_mode=False
    )

    # 1. Non-sudo wallet is rejected.
    wrong_client = FakeClient(sudo_key=ss58_encode(bytes([0xEE]) * 32, 42))
    app_ctx = SimpleNamespace(
        wallet_path=str(tmp_path),
        wallet=lambda: sudo_wallet,
        dry_run=False,
        wallet_password_file=None,
        macos_password=False,
        keychain_password=False,
        confirm=Mock(),
        output=output,
        run=lambda cb: asyncio.run(cb(wrong_client)),
    )
    monkeypatch.setattr(wallet_commands, "ctx_of", lambda _ctx: app_ctx)
    monkeypatch.setattr(wallet_commands, "confirm_wallet", lambda *a, **k: None)
    with pytest.raises(typer.Exit) as exc:
        wallet_commands.recover_pq(
            SimpleNamespace(obj=app_ctx),
            target=safe_h160,
            migration_type="ml-dsa-65",
            pq_public=pub_hex,
            pq_wallet_name=None,
            generate_pq=False,
            prepare_only=False,
            mapped_ss58_override=None,
        )
    assert exc.value.exit_code == 1
    assert "not the on-chain sudo key" in output.error.call_args.args[0]

    # 2. Dry-run previews contract status & call_hex without confirming or submitting.
    client = FakeClient(sudo_key=sudo_ss58)
    app_ctx.run = lambda cb: asyncio.run(cb(client))
    app_ctx.dry_run = True
    wallet_commands.recover_pq(
        SimpleNamespace(obj=app_ctx),
        target=safe_h160,
        migration_type="ml-dsa-65",
        pq_public=pub_hex,
        pq_wallet_name=None,
        generate_pq=False,
        prepare_only=False,
        mapped_ss58_override=None,
    )
    preview = output.detail.call_args.args[1]
    assert preview["dry_run"] is True
    assert preview["is_contract"] is True
    assert preview["evm_alias"] is False
    assert preview["ec_frozen"] is True
    assert preview["call_hex"] == "0x220e"
    assert not submitted_calls

    # 3. Full sudo submission binds Safe H160 and verifies PqKeyOf + PqKeyOfH160 at finalized block.
    app_ctx.dry_run = False
    wallet_commands.recover_pq(
        SimpleNamespace(obj=app_ctx),
        target=safe_h160,
        migration_type="ml-dsa-65",
        pq_public=pub_hex,
        pq_wallet_name=None,
        generate_pq=False,
        prepare_only=False,
        mapped_ss58_override=None,
    )
    assert len(submitted_calls) == 1
    sudo_outer, submit_kwargs = submitted_calls[0]
    assert sudo_outer.module == "Sudo"
    assert sudo_outer.function == "sudo"
    inner_call = sudo_outer.params["call"].call
    assert (inner_call.module, inner_call.function) == ("PqKeys", "governance_recover")
    assert inner_call.params == {
        "target": {"H160": bytes.fromhex(safe_h160[2:])},
        "scheme": "MlDsa65",
        "pq_public": pub_bytes,
    }
    assert submit_kwargs["wait_for_finalization"] is True
    done = output.detail.call_args.args[1]
    assert done["recovered"] is True
    assert done["verified"] is True
    assert done["is_contract"] is True
    assert done["block_hash"] == "0x" + "cc" * 32


def test_h160_status_resolves_evm_alias_and_safe_contract_states():
    alias_owner = ss58_encode(bytes([0x66] * 20 + [0x77] * 12), 42)
    alias_h160 = "0x" + "66" * 20
    safe_h160 = "0x" + "77" * 20
    safe_mapped = ss58_encode(
        bytes(bittensor_core.evm_mapped_account(bytes.fromhex(safe_h160[2:])))
    )
    ml_pub = bytes([0x88]) * 1952

    class Substrate:
        def __init__(self, *, alias=None, code=b"", bound=None, mirrored=None, frozen=False):
            self.alias = alias
            self.code = code
            self.bound = bound
            self.mirrored = mirrored
            self.frozen = frozen

        async def query(self, pallet, storage, args):
            if (pallet, storage) == ("HashedAccounts", "EvmAliases"):
                return self.alias
            if (pallet, storage) == ("EVM", "AccountCodes"):
                return self.code
            if storage == "PqKeyOfH160":
                return self.bound
            if storage == "PqKeyOf":
                return self.mirrored if args == [self.alias or safe_mapped] else None
            if storage == "EcFrozen":
                return self.frozen
            return None

    # 1. Recovered EvmAlias shows evm_alias=True, mapped_ss58=owner, evm_enforcement=True.
    out = SimpleNamespace(detail=Mock(), error=Mock())
    sub = Substrate(
        alias=alias_owner,
        bound={"scheme": "MlDsa65", "public": ml_pub},
        mirrored={"scheme": "MlDsa65", "public": ml_pub},
        frozen=True,
    )
    seed.h160_status(
        SimpleNamespace(
            output=out,
            run=lambda cb: asyncio.run(cb(SimpleNamespace(_substrate=SimpleNamespace(raw=sub)))),
        ),
        alias_h160,
    )
    fields = out.detail.call_args.args[1]
    assert fields["mapped_ss58"] == alias_owner
    assert fields["evm_alias"] is True
    assert fields["is_contract"] is False
    assert fields["evm_enforcement"] is True
    assert fields["pq_evm_call_available"] is True

    # 2. Frozen unbound Safe contract recommends `btcli wallet recover-pq`.
    out = SimpleNamespace(detail=Mock(), error=Mock())
    sub = Substrate(code=b"\x60\x00\x60\x00\xf3", frozen=True)
    seed.h160_status(
        SimpleNamespace(
            output=out,
            run=lambda cb: asyncio.run(cb(SimpleNamespace(_substrate=SimpleNamespace(raw=sub)))),
        ),
        safe_h160,
    )
    fields = out.detail.call_args.args[1]
    assert fields["mapped_ss58"] == safe_mapped
    assert fields["is_contract"] is True
    assert fields["evm_alias"] is False
    assert "btcli wallet recover-pq" in fields["note"]
