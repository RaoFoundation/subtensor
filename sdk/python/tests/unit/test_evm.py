"""Unit tests for ``bittensor.evm`` address math, conversions, and ABI helpers."""

from __future__ import annotations

import json
import stat
from pathlib import Path

import pytest
from eth_abi import decode as abi_decode
from eth_account import Account
from eth_account.messages import encode_defunct
from eth_utils import keccak

from bittensor.balance import Balance
from bittensor.evm import addresses, precompiles, rpc, transactions
from bittensor.evm.keys import create_evm_key, keyfile_path, write_keystore_file
from bittensor.sp_core import Keypair
from tests.harness.samples import ALICE, ALICE_HOT, BOB_HOT

# Vectors for Frontier HashedAddressMapping<BlakeTwo256>: ss58(blake2_256(b"evm:" ++ h160)).
H160_TO_SS58_VECTORS = {
    "0x1111111111111111111111111111111111111111": (
        "5DDYKUgyHe2Sx8a9oTZPAXrgFaTiGnYZXrecNdeC9bG7TbtX"
    ),
    "0xabababababababababababababababababababab": (
        "5F2S3KWCNrTLuuwPbA6b3kSBveGS27yVvQVipym8TwcvP2cs"
    ),
    "0x1234567890123456789012345678901234567890": (
        "5Ettm6fSye3WnsW22Z1UNYa7Mo4gm2KQdcVYHs6rYuJHnhtj"
    ),
}


class TestAddressMath:
    @pytest.mark.parametrize("h160,expected", H160_TO_SS58_VECTORS.items())
    def test_h160_to_ss58(self, h160: str, expected: str):
        assert addresses.h160_to_ss58(h160) == expected

    def test_ss58_to_pubkey_round_trip(self):
        pubkey = addresses.ss58_to_pubkey(ALICE_HOT)
        assert addresses.pubkey_to_ss58(pubkey) == ALICE_HOT

    def test_ss58_to_h160_truncated_is_twenty_bytes(self):
        truncated = addresses.ss58_to_h160_truncated(ALICE)
        assert len(truncated) == 42
        assert truncated.startswith("0x")
        pubkey_prefix = addresses.ss58_to_pubkey(ALICE)[2:42]
        assert truncated == f"0x{pubkey_prefix}"


class TestWeiConversion:
    def test_balance_to_wei_and_back(self):
        balance = Balance.from_tao("1.5")
        wei = rpc.balance_to_wei(balance)
        assert wei == 1_500_000_000 * rpc.WEI_PER_TAO // 1_000_000_000
        assert rpc.wei_to_balance(wei) == balance

    def test_wei_to_balance_truncates_sub_rao_dust(self):
        one_rao_wei = rpc.WEI_PER_TAO // 1_000_000_000
        assert rpc.wei_to_balance(one_rao_wei - 1).rao == 0


class TestAssociationProof:
    def test_block_hash_matches_scale_u64_le(self):
        block_number = 42
        expected = keccak(block_number.to_bytes(8, "little"))
        hotkey_pubkey = bytes.fromhex(addresses.ss58_to_pubkey(BOB_HOT)[2:])
        account = Account.create()
        signature, _ = transactions.association_proof(account, BOB_HOT, block_number)
        assert len(signature) == 132  # 0x + 65-byte ECDSA signature hex
        recovered = Account.recover_message(
            encode_defunct(primitive=hotkey_pubkey + expected),
            signature=signature,
        )
        assert recovered == account.address

    def test_fixed_ms_proof_binds_the_full_native_identity_to_a_separate_evm_key(self):
        hotkey = Keypair.create_from_seed(bytes([72]) * 32, crypto_type=8)
        native_identity = bytes(hotkey.public_key)
        assert len(native_identity) == 32
        evm = Account.from_key(bytes([73]) * 32)
        signature, block_number = transactions.association_proof(evm, hotkey.ss58_address, 7200)
        block_hash = keccak(block_number.to_bytes(8, "little"))
        assert (
            Account.recover_message(
                encode_defunct(primitive=native_identity + block_hash), signature=signature
            )
            == evm.address
        )
        # Sharing only the truncated H160 must not authenticate another native
        # identity. Association proofs cover the remaining twelve bytes too.
        other_identity = native_identity[:-1] + bytes([native_identity[-1] ^ 1])
        assert (
            Account.recover_message(
                encode_defunct(primitive=other_identity + block_hash), signature=signature
            )
            != evm.address
        )


class TestPrecompileEncoding:
    def test_coerce_argument_accepts_ss58_for_bytes32(self):
        fn_abi = precompiles.get_precompile("staking-v2").function("addStake")
        data = precompiles.encode_call(fn_abi, [BOB_HOT, 1_000_000_000, 1])
        assert data.startswith("0x")
        assert len(data) > 10

    def test_balance_transfer_encode(self):
        fn_abi = precompiles.get_precompile("balance-transfer").function("transfer")
        data = precompiles.encode_call(fn_abi, [addresses.ss58_to_pubkey(ALICE)])
        assert data.startswith("0x")

    def test_total_coldkey_stake_on_subnet_encode(self):
        fn_abi = precompiles.get_precompile("staking-v2").function("getTotalColdkeyStakeOnSubnet")
        data = precompiles.encode_call(fn_abi, [BOB_HOT, 1])
        assert data.startswith("0x")

    @pytest.mark.parametrize(
        "function_name",
        ["approve", "increaseAllowance", "decreaseAllowance", "transferStakeFrom"],
    )
    def test_staking_v2_state_changers_are_nonpayable(self, function_name: str):
        fn_abi = precompiles.get_precompile("staking-v2").function(function_name)
        assert fn_abi["stateMutability"] == "nonpayable"

    def test_new_bounded_array_calls_encode(self):
        claim_root = precompiles.get_precompile("staking-v2").function("claimRoot")
        assert precompiles.encode_call(claim_root, ["[1, 2]"]).startswith("0x")

        batch_commit = precompiles.get_precompile("neuron").function("batchCommitWeights")
        assert precompiles.encode_call(
            batch_commit,
            ["[1, 2]", ["0x" + "11" * 32, "0x" + "22" * 32]],
        ).startswith("0x")

    def test_liquid_alpha_consensus_mode_calls_encode(self):
        subnet = precompiles.get_precompile("subnet")
        getter = subnet.function("getLiquidAlphaConsensusMode")
        setter = subnet.function("setLiquidAlphaConsensusMode")

        assert precompiles.encode_call(getter, [1]).startswith("0x")
        assert precompiles.encode_call(setter, [1, 2]).startswith("0x")
        assert getter["outputs"] == [{"internalType": "uint8", "name": "", "type": "uint8"}]
        assert setter["stateMutability"] == "payable"

    def test_gamma_precompile_is_registered_at_its_index(self):
        gamma = precompiles.get_precompile("gamma")
        assert gamma.address == "0x0000000000000000000000000000000000000814"
        assert all(fn["stateMutability"] != "payable" for fn in gamma.functions())

    def test_gamma_params_name_gamma_abi_inputs(self):
        gamma = precompiles.get_precompile("gamma")
        for function_name, names in precompiles._GAMMA_PARAMS.items():
            assert names <= {param["name"] for param in gamma.function(function_name)["inputs"]}

    @pytest.mark.parametrize(
        "function_name,args,expected",
        [
            (
                "mintGamma",
                [BOB_HOT, 1, 1_000_000_000, 100_000_000, True, 2_500_000_000],
                {
                    "amount": "1,000,000,000 rao (= 1.000000000 TAO/alpha)",
                    "minAmountOut": "100,000,000 (= 0.100000000 gamma)",
                    "dailySpendCap": "2,500,000,000 (= 2.500000000 gamma)",
                },
            ),
            (
                "withdrawGamma",
                [BOB_HOT, 1, 2**64 - 1],
                {"amount": "18,446,744,073,709,551,615 (= 18,446,744,073.709551615 gamma)"},
            ),
        ],
    )
    def test_gamma_previews_show_gamma_amounts_in_gamma_and_tao_in_tao(
        self, function_name: str, args: list, expected: dict[str, str]
    ):
        fn_abi = precompiles.get_precompile("gamma").function(function_name)
        described = precompiles.describe_arguments(fn_abi, args)
        for name, shown in expected.items():
            assert described[name] == shown

    def test_bool_arguments_refuse_unknown_spellings(self):
        cap = precompiles.get_precompile("gamma").function("setGammaDepositDailySpendCap")
        types = [param["type"] for param in cap["inputs"]]
        for spelling, flag in (("false", False), ("true", True)):
            data = precompiles.encode_call(cap, [BOB_HOT, 1, spelling, 0])
            assert abi_decode(types, bytes.fromhex(data[10:]))[2] is flag
        with pytest.raises(ValueError, match="ture"):
            precompiles.encode_call(cap, [BOB_HOT, 1, "ture", 1_000_000_000])

    def test_integer_coercion_checks_bounds_and_nine_decimals_handles_negatives(self):
        assert precompiles.coerce_argument("uint64", "0") == 0
        assert precompiles.coerce_argument("uint8", "255") == 255
        assert precompiles.coerce_argument("int8", "-128") == -128
        assert precompiles.coerce_argument("int8", "127") == 127
        for abi_type, bad in (
            ("uint64", "-1"),
            ("uint8", "256"),
            ("int8", "-129"),
            ("int8", "128"),
        ):
            with pytest.raises(ValueError, match=abi_type):
                precompiles.coerce_argument(abi_type, bad)
        assert precompiles._nine_decimals(-1) == "-0.000000001"
        assert precompiles._nine_decimals(-1_000_000_001) == "-1.000000001"

    def test_coerce_argument_rejects_bare_and_wrong_length_bytes(self):
        bare_h160 = "11" * 20
        for bad in (bare_h160, "0x" + bare_h160, "0x" + "11" * 31, "0x" + "11" * 33, "0xzz"):
            with pytest.raises(ValueError):
                precompiles.coerce_argument("bytes32", bad)
        with pytest.raises(ValueError, match="bytes20"):
            precompiles.coerce_argument("bytes20", "0x1234")
        with pytest.raises(ValueError, match="bytes"):
            precompiles.coerce_argument("bytes", bare_h160)

        assert precompiles.coerce_argument("bytes32", "0x" + "ab" * 32) == bytes.fromhex("ab" * 32)
        assert precompiles.coerce_argument("bytes20", "0x" + bare_h160) == bytes.fromhex(bare_h160)
        assert precompiles.coerce_argument("bytes", "0xdeadbeef") == bytes.fromhex("deadbeef")

    def test_pq_evm_transfer_routes_bare_40_hex_as_h160(self, monkeypatch):
        from types import SimpleNamespace

        import typer

        from bittensor.cli.commands.evm import pq as pq_cmd

        captured: dict = {}
        errors: list[str] = []
        monkeypatch.setattr(
            pq_cmd,
            "_review_and_confirm_pq_evm_call",
            lambda _ctx, **kw: captured.update(kw) or {"ok": True},
        )
        monkeypatch.setattr(
            pq_cmd,
            "ctx_of",
            lambda _ctx: SimpleNamespace(
                output=SimpleNamespace(
                    detail=lambda *a, **k: None,
                    error=errors.append,
                )
            ),
        )
        ctx = SimpleNamespace(obj=None)

        def run(dest: str) -> None:
            captured.clear()
            pq_cmd.transfer(
                ctx,
                pq_wallet_name="pq_evm",
                dest=dest,
                amount="1",
                gas_limit=100_000,
                max_fee=10_000_000_000,
                password_stdin=False,
            )

        bare_h160 = "ab" * 20
        run(bare_h160)
        assert (captured["target"], captured["data"]) == (bytes.fromhex(bare_h160), b"")

        for prefixed in ("0x" + "Ab" * 20, "0X" + "Ab" * 20):
            assert addresses.is_h160(prefixed)
            assert addresses.normalize_h160(prefixed) == "0x" + bare_h160
            run(prefixed)
            assert (captured["target"], captured["data"]) == (bytes.fromhex(bare_h160), b"")

        run(ALICE)
        balance_precompile = precompiles.get_precompile("balance-transfer")
        assert captured["target"] == bytes.fromhex(balance_precompile.address[2:])
        assert captured["data"].endswith(bytes.fromhex(addresses.ss58_to_pubkey(ALICE)[2:]))

        for bad_hex in ("0x" + "ab" * 32, "0X" + "ab" * 32):
            with pytest.raises(typer.Exit):
                run(bad_hex)
            assert not captured
        assert len(errors) == 2


# The vendored ABIs in bittensor/evm/abi must stay in sync with the canonical
# .abi artifacts in precompiles/src/solidity (see the bittensor.evm.precompiles
# module docstring for why they are vendored). Only checkable in the monorepo;
# skipped in a standalone sdist/wheel checkout where precompiles/ doesn't exist.
_VENDORED_ABI_DIR = Path(precompiles.__file__).parent / "abi"
_CANONICAL_ABI_DIR = Path(__file__).parents[4] / "precompiles" / "src" / "solidity"


@pytest.mark.skipif(
    not _CANONICAL_ABI_DIR.is_dir(),
    reason="canonical .abi files only exist in the subtensor monorepo",
)
class TestVendoredAbiSync:
    @pytest.mark.parametrize(
        "json_path",
        sorted(_VENDORED_ABI_DIR.glob("*.json")),
        ids=lambda p: p.stem,
    )
    def test_vendored_abi_matches_canonical(self, json_path: Path):
        canonical_path = _CANONICAL_ABI_DIR / f"{json_path.stem}.abi"
        assert canonical_path.is_file(), (
            f"{json_path.name} has no counterpart at {canonical_path}; "
            "remove the vendored copy or add the canonical .abi file"
        )
        vendored = json.loads(json_path.read_text())
        canonical = json.loads(canonical_path.read_text())
        assert vendored == canonical, (
            f"{json_path.name} has drifted from {canonical_path.name}; "
            "re-vendor it from precompiles/src/solidity"
        )

    def test_every_registered_abi_file_is_vendored(self):
        for precompile in precompiles.PRECOMPILES.values():
            assert (_VENDORED_ABI_DIR / precompile.abi_file).is_file()


class TestKeystorePermissions:
    def test_write_keystore_file_is_owner_only(self, tmp_path):
        path = tmp_path / "nested" / "key"
        write_keystore_file(path, {"address": "0x" + "11" * 20, "crypto": {}})
        mode = path.stat().st_mode & 0o777
        assert mode == stat.S_IRUSR | stat.S_IWUSR

    def test_overwriting_a_readable_keystore_makes_it_owner_only(self, tmp_path):
        create_evm_key("k", "w", str(tmp_path), password="pw")
        path = keyfile_path("k", "w", str(tmp_path))
        path.chmod(0o644)
        info = create_evm_key("k", "w", str(tmp_path), password="pw", overwrite=True)
        assert path.stat().st_mode & 0o777 == stat.S_IRUSR | stat.S_IWUSR
        assert json.loads(path.read_text())["address"].lower() == info.address[2:].lower()
        assert [p.name for p in path.parent.iterdir()] == ["k"]

    @pytest.mark.parametrize(
        ("name", "wallet_name"), [("../../coldkey", "w"), ("..", "w"), ("k", "..")]
    )
    def test_key_names_cannot_leave_the_wallet_dir(self, tmp_path, name, wallet_name):
        with pytest.raises(ValueError, match="without path separators"):
            keyfile_path(name, wallet_name, str(tmp_path))
