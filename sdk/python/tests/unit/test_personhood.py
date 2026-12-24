"""Unit tests for proof-of-personhood intents, preflights, reads, errors, and precompile catalog."""

from __future__ import annotations

import asyncio

import pytest
from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode

from bittensor import Client
from bittensor._transport.runtime_api import (
    decode_runtime_api_result,
    encode_runtime_api_params,
)
from bittensor.balance import Balance
from bittensor.error_descriptions import DESCRIPTIONS
from bittensor.error_map import NAME_TO_CODE, ErrorCode
from bittensor.evm import precompiles
from bittensor.evm.addresses import pubkey_to_ss58, ss58_to_pubkey
from bittensor.hashed import descriptor_value
from bittensor.intents import (
    AttestPersonhood,
    Batch,
    RevokePersonhood,
    UnlinkPersonhood,
    build,
)
from bittensor.reads import Attestation
from bittensor.receiving import receiving_address
from bittensor.result import BittensorError
from bittensor.sp_core import CRYPTO_HASHED, Keypair
from tests.conftest import golden_codec
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE, ALICE_HOT, BOB, BOB_HOT, dev_wallet

CHARLIE = Keypair.create_from_uri("//Charlie").ss58_address

PERSON_A = "0x" + "11" * 32
PERSON_B = "0x" + "22" * 32


def _neuron(uid: int, hotkey: str, coldkey: str) -> dict:
    return {
        "uid": uid,
        "hotkey": hotkey,
        "coldkey": coldkey,
        "active": True,
        "validator_permit": False,
        "last_update": 10,
        "stake": [],
    }


class TestPersonhoodIntents:
    def test_attest_normalizes_person_id_and_composes_call(self):
        substrate = FakeSubstrate()
        wallet = dev_wallet()
        intent = build(
            "attest_personhood",
            {"coldkey_ss58": BOB, "person_id": "AA" * 32, "expires_at": 500},
        )
        assert isinstance(intent, AttestPersonhood)
        assert intent.person_id == "0x" + "aa" * 32
        composed = asyncio.run(intent.build(substrate, wallet))
        assert composed.module == "Personhood"
        assert composed.function == "attest"
        assert composed.params == {
            "coldkey": BOB,
            "person_id": bytes.fromhex("aa" * 32),
            "expires_at": 500,
        }

    @pytest.mark.parametrize(
        "bad_id",
        ["0x" + "00" * 32, "0x1234", "not-hex", ""],
    )
    def test_attest_rejects_invalid_person_id(self, bad_id: str):
        with pytest.raises(BittensorError):
            AttestPersonhood(coldkey_ss58=BOB, person_id=bad_id)

    @pytest.mark.parametrize("bad_expiry", [0, -1, 2**64, True, 1.5])
    def test_attest_rejects_invalid_expiry(self, bad_expiry):
        with pytest.raises(BittensorError):
            AttestPersonhood(coldkey_ss58=BOB, person_id=PERSON_A, expires_at=bad_expiry)

    def test_revoke_and_unlink_compose_expected_calls(self):
        substrate = FakeSubstrate()
        wallet = dev_wallet()
        revoke = RevokePersonhood(coldkey_ss58=BOB)
        unlink = UnlinkPersonhood(attester_ss58=ALICE)

        revoked = asyncio.run(revoke.build(substrate, wallet))
        assert revoked.module == "Personhood"
        assert revoked.function == "revoke"
        assert revoked.params == {"coldkey": BOB}

        unlinked = asyncio.run(unlink.build(substrate, wallet))
        assert unlinked.module == "Personhood"
        assert unlinked.function == "unlink"
        assert unlinked.params == {"attester": ALICE}

    def test_attest_preflight_checks_expiry_update_wallet_and_malformed_rows(self):
        substrate = FakeSubstrate()
        substrate.block = 100
        alice_wallet = dev_wallet("//Alice", "//Alice//hot")
        bob_wallet = dev_wallet("//Bob", "//Bob//hot")
        client = Client(substrate=substrate)

        # New insert reports refundable hold and accepts Wallet objects + expires_at > head + 1.
        ok_plan = asyncio.run(
            client.plan(
                AttestPersonhood(coldkey_ss58=bob_wallet, person_id=PERSON_A, expires_at=102),
                alice_wallet,
            )
        )
        assert ok_plan.ok
        assert any("refundable" in e for e in ok_plan.effects)

        # expires_at <= head + 1 always fails on chain because earliest inclusion is block head + 1.
        for bad_exp in (100, 101):
            past_plan = asyncio.run(
                client.plan(
                    AttestPersonhood(coldkey_ss58=BOB, person_id=PERSON_A, expires_at=bad_exp),
                    alice_wallet,
                )
            )
            assert not past_plan.ok
            assert any("greater than next block" in v for v in past_plan.violations)

        # In-place update reports unchanged deposit hold.
        substrate.seed(
            "Personhood",
            "Attestations",
            [ALICE, BOB],
            {"person_id": PERSON_A, "expires_at": None, "deposit": 1_000_000},
        )
        update_plan = asyncio.run(
            client.plan(AttestPersonhood(coldkey_ss58=BOB, person_id=PERSON_B), alice_wallet)
        )
        assert update_plan.ok
        assert any("unchanged" in e for e in update_plan.effects)

        # Valid attest-then-revoke batch is not blocked by pre-batch absence of the row.
        batch_plan = asyncio.run(
            client.plan(
                Batch(
                    [
                        AttestPersonhood(coldkey_ss58=CHARLIE, person_id=PERSON_A),
                        RevokePersonhood(coldkey_ss58=CHARLIE),
                    ]
                ),
                alice_wallet,
            )
        )
        assert batch_plan.ok

        # Malformed stored record raises instead of silently reporting a zero deposit.
        substrate.seed("Personhood", "Attestations", [ALICE, CHARLIE], {})
        with pytest.raises(ValueError, match="malformed attestation"):
            asyncio.run(
                client.plan(
                    AttestPersonhood(coldkey_ss58=CHARLIE, person_id=PERSON_A), alice_wallet
                )
            )
        with pytest.raises(ValueError, match="malformed attestation"):
            asyncio.run(client.plan(RevokePersonhood(coldkey_ss58=CHARLIE), alice_wallet))

    def test_attest_accepts_registered_hashed_receiving_address(self):
        substrate = FakeSubstrate()
        substrate.seed("AdminUtils", "HashedAccountsEnabled", [], True)
        substrate.seed_constant("HashedAccounts", "RegistrationDeposit", 200_000_000)
        hashed = Keypair.create_from_seed(bytes([77]) * 32, CRYPTO_HASHED)
        substrate.seed(
            "HashedAccounts",
            "Accounts",
            [hashed.ss58_address],
            {
                "descriptor": descriptor_value(bytes(hashed.hashed_descriptor)),
                "generation": 0,
                "commitment": hashed.hashed_current_commitment,
            },
        )
        addr = receiving_address(hashed)
        alice_wallet = dev_wallet("//Alice", "//Alice//hot")
        client = Client(substrate=substrate)
        plan = asyncio.run(
            client.plan(AttestPersonhood(coldkey_ss58=addr, person_id=PERSON_A), alice_wallet)
        )
        assert plan.ok
        built = asyncio.run(
            AttestPersonhood(coldkey_ss58=addr, person_id=PERSON_A).build(substrate, alice_wallet)
        )
        assert built.params["coldkey"] == hashed.ss58_address

    def test_revoke_and_unlink_preflight_warn_on_missing_and_reversed_direction(self):
        substrate = FakeSubstrate()
        alice_wallet = dev_wallet("//Alice", "//Alice//hot")
        bob_wallet = dev_wallet("//Bob", "//Bob//hot")
        client = Client(substrate=substrate)

        # Missing row warns before signing without blocking atomic batches.
        missing = asyncio.run(client.plan(RevokePersonhood(coldkey_ss58=BOB), alice_wallet))
        assert missing.ok
        assert any("no attestation currently exists" in w for w in missing.warnings)

        # Seed Alice -> Bob; if Bob calls revoke_personhood(Alice), hint unlink_personhood.
        substrate.seed(
            "Personhood",
            "Attestations",
            [ALICE, BOB],
            {"person_id": PERSON_A, "expires_at": None, "deposit": 1_000_000},
        )
        reversed_plan = asyncio.run(client.plan(RevokePersonhood(coldkey_ss58=ALICE), bob_wallet))
        assert reversed_plan.ok
        assert any("unlink_personhood" in w for w in reversed_plan.warnings)

        # Existing row reports refund destination in effects and facts.
        unlink_plan = asyncio.run(client.plan(UnlinkPersonhood(attester_ss58=ALICE), bob_wallet))
        assert unlink_plan.ok
        assert any(ALICE in e and "τ0.001000000" in e for e in unlink_plan.effects)


class TestPersonhoodReads:
    def test_attestation_handles_absent_active_inclusive_and_expired(self):
        substrate = FakeSubstrate()
        substrate.block = 100
        client = Client(substrate=substrate)

        assert asyncio.run(client.identity.attestation(ALICE, BOB)) is None

        substrate.seed(
            "Personhood",
            "Attestations",
            [ALICE, BOB],
            {
                "person_id": bytes.fromhex("11" * 32),
                "expires_at": 100,
                "deposit": 1_000_000,
            },
        )
        active = asyncio.run(client.identity.attestation(ALICE, BOB))
        assert active == Attestation(
            attester=ALICE,
            coldkey=BOB,
            person_id=PERSON_A,
            expires_at=100,
            valid=True,
            deposit=Balance.from_rao(1_000_000),
        )

        substrate.block = 101
        expired = asyncio.run(client.identity.attestation(ALICE, BOB))
        assert expired is not None
        assert expired.valid is False
        assert expired.person_id == PERSON_A
        assert expired.expires_at == 100

    @pytest.mark.parametrize(
        "malformed",
        [
            {},
            {"person_id": "0x1234", "expires_at": None, "deposit": 1_000_000},
            {"person_id": PERSON_A, "expires_at": True, "deposit": 1_000_000},
            {"person_id": PERSON_A, "expires_at": None, "deposit": -1},
        ],
    )
    def test_attestation_rejects_malformed_records(self, malformed):
        substrate = FakeSubstrate()
        substrate.seed("Personhood", "Attestations", [ALICE, BOB], malformed)
        client = Client(substrate=substrate)
        with pytest.raises(ValueError):
            asyncio.run(client.identity.attestation(ALICE, BOB))

    def test_subnet_personhood_and_coldkey_batch_deduplicate_in_single_rpc(self):
        substrate = FakeSubstrate()
        substrate.block = 50
        substrate.seed_runtime(
            "NeuronInfoRuntimeApi",
            "get_neurons_lite",
            [
                _neuron(0, ALICE_HOT, ALICE),
                _neuron(1, BOB_HOT, ALICE),
                _neuron(2, BOB_HOT, BOB),
            ],
        )
        substrate.seed(
            "Personhood",
            "Attestations",
            [ALICE, ALICE],
            {
                "person_id": PERSON_A,
                "expires_at": None,
                "deposit": 1_000_000,
            },
        )
        substrate.seed(
            "Personhood",
            "Attestations",
            [ALICE, BOB],
            {
                "person_id": PERSON_B,
                "expires_at": 49,
                "deposit": 1_000_000,
            },
        )

        batch_calls: list[list[list]] = []
        orig_query_batch = substrate.query_batch

        async def recording_query_batch(module, item, param_sets, block_hash=None):
            batch_calls.append(param_sets)
            return await orig_query_batch(module, item, param_sets, block_hash=block_hash)

        substrate.query_batch = recording_query_batch
        client = Client(substrate=substrate)

        rows = asyncio.run(client.identity.subnet_personhood(1, ALICE))
        assert len(batch_calls) == 1
        assert batch_calls[0] == [[ALICE, ALICE], [ALICE, BOB]]
        assert [(r["uid"], r["valid"], r["person_id"]) for r in rows] == [
            (0, True, PERSON_A),
            (1, True, PERSON_A),
            (2, False, PERSON_B),
        ]
        assert set(rows[0].keys()) == {
            "uid",
            "hotkey",
            "coldkey",
            "valid",
            "person_id",
            "expires_at",
        }

        by_ck = asyncio.run(client.identity.attestations_for_coldkeys(ALICE, [ALICE, ALICE, BOB]))
        assert len(batch_calls) == 2
        assert batch_calls[1] == [[ALICE, ALICE], [ALICE, BOB]]
        assert by_ck[ALICE] is not None and by_ck[ALICE].valid is True
        assert by_ck[BOB] is not None and by_ck[BOB].valid is False

    def test_attester_attestations_lists_active_before_expired(self):
        substrate = FakeSubstrate()
        substrate.block = 50
        substrate.seed_map(
            "Personhood",
            "Attestations",
            [
                (
                    (ALICE, ALICE),
                    {"person_id": PERSON_A, "expires_at": 49, "deposit": 1_000_000},
                ),
                (
                    (ALICE, BOB),
                    {"person_id": PERSON_B, "expires_at": 60, "deposit": 1_000_000},
                ),
                (
                    (BOB, ALICE),
                    {"person_id": PERSON_A, "expires_at": None, "deposit": 1_000_000},
                ),
            ],
        )
        client = Client(substrate=substrate)
        rows = asyncio.run(client.identity.attester_attestations(ALICE))
        assert [(r["coldkey"], r["valid"], r["person_id"]) for r in rows] == [
            (BOB, True, PERSON_B),
            (ALICE, False, PERSON_A),
        ]


PROVIDER = "0x" + "ab" * 20
MULTICALL3 = "0xcA11bde05977b3631167028862bE2a173976CA11"
ETH_CALL = ("EthereumRuntimeRPCApi", "call")
NOT_LINKED = (True, bytes(32))
ALICE_ID = ss58_to_pubkey(ALICE)
BOB_ID = ss58_to_pubkey(BOB)

RETURNED = b"\x00\x01"  # ExitReason::Succeed(Returned)
STOPPED = b"\x00\x00"  # ExitReason::Succeed(Stopped)
OUT_OF_GAS = b"\x01\x09"  # ExitReason::Error(OutOfGas)
REVERTED = b"\x02\x00"  # ExitReason::Revert(Reverted)


def _scale_bytes(data: bytes) -> bytes:
    return golden_codec().encode_compact(len(data)) + data


def _evm_result(exit_reason: bytes, output: bytes = b"") -> dict:
    """The runtime's answer to an EVM call, decoded by the real codec."""
    used_gas, no_weight_info, no_logs = bytes(64), b"\x00", b"\x00"
    raw = b"\x00" + exit_reason + _scale_bytes(output) + used_gas + no_weight_info + no_logs
    return decode_runtime_api_result(golden_codec(), *ETH_CALL, raw)


class _ContractChain(FakeSubstrate):
    """A chain where Multicall3 reaches one provider contract.

    ``answers`` maps a coldkey to the contract's ``(success, returned bytes)``; every
    other coldkey is not linked. ``asked`` records the coldkeys of each call. The head
    moves on after every runtime call, so a read that does not pin its block shows.
    """

    def __init__(self, answers: dict[str, tuple[bool, bytes]]):
        super().__init__()
        self.answers = {ss58_to_pubkey(ck): answer for ck, answer in answers.items()}
        self.asked: list[list[str]] = []
        self.pinned: list[str] = []
        self.params: list[list] = []
        self.returned: list[str] = []

    async def runtime_call(self, api, method, params, block_hash=None):
        self.pinned.append(block_hash)
        self.block += 1
        if (api, method) != ETH_CALL:
            return await super().runtime_call(api, method, params, block_hash)
        self.params.append(params)
        calldata = bytes.fromhex(params[2][2:])
        assert calldata[:4].hex() == "82ad56cb"  # aggregate3((address,bool,bytes)[])
        (questions,) = abi_decode(["(address,bool,bytes)[]"], calldata[4:])
        coldkeys = []
        for target, allow_failure, question in questions:
            assert (target, allow_failure) == (PROVIDER, True)
            assert question[:4].hex() == "7df7a218"  # personOf(bytes32)
            coldkeys.append("0x" + question[4:].hex())
        self.asked.append(coldkeys)
        answers = [self.answers.get(ck, NOT_LINKED) for ck in coldkeys]
        result = _evm_result(RETURNED, abi_encode(["(bool,bytes)[]"], [answers]))
        self.returned.append(result["Ok"]["value"])
        return result


class TestPersonhoodContractProvider:
    def test_attestation_asks_the_contract(self):
        substrate = _ContractChain({ALICE: (True, bytes.fromhex(PERSON_A[2:]))})
        # A row under the same coldkey must not be mixed in.
        substrate.seed(
            "Personhood",
            "Attestations",
            [ALICE, ALICE],
            {"person_id": PERSON_B, "expires_at": None, "deposit": 1_000_000},
        )
        client = Client(substrate=substrate)

        linked = asyncio.run(client.identity.attestation(PROVIDER, ALICE))
        assert linked == Attestation(
            attester=PROVIDER,
            coldkey=ALICE,
            person_id=PERSON_A,
            expires_at=None,
            valid=True,
            deposit=None,
        )
        assert asyncio.run(client.identity.attestation(PROVIDER, BOB)) is None
        assert substrate.asked == [[ALICE_ID], [BOB_ID]]

    def test_the_call_encodes_to_what_the_runtime_takes(self):
        substrate = _ContractChain({})
        asyncio.run(Client(substrate=substrate).identity.attestation(PROVIDER, ALICE))
        question = bytes.fromhex("7df7a218" + ALICE_ID[2:])
        calldata = bytes.fromhex("82ad56cb") + abi_encode(
            ["(address,bool,bytes)[]"], [[(PROVIDER, True, question)]]
        )
        expected = [
            bytes(20),  # from
            bytes.fromhex(MULTICALL3[2:]),  # to
            _scale_bytes(calldata),
            bytes(32),  # value
            (50_000_000).to_bytes(32, "little"),  # gas limit
            bytes(3),  # no fees and no nonce
            bytes(1),  # not an estimate
            bytes(2),  # no access list and no authorization list
        ]
        encoded = encode_runtime_api_params(golden_codec(), *ETH_CALL, substrate.params[0])
        assert encoded.removeprefix("0x") == b"".join(expected).hex()

    def test_subnet_is_answered_in_one_call(self):
        substrate = _ContractChain({ALICE: (True, bytes.fromhex(PERSON_A[2:]))})
        substrate.seed_runtime(
            "NeuronInfoRuntimeApi",
            "get_neurons_lite",
            [
                _neuron(0, ALICE_HOT, ALICE),
                _neuron(1, BOB_HOT, ALICE),
                _neuron(2, CHARLIE, BOB),
            ],
        )
        client = Client(substrate=substrate)

        rows = asyncio.run(client.identity.subnet_personhood(1, PROVIDER))
        assert [(r["uid"], r["valid"], r["person_id"], r["expires_at"]) for r in rows] == [
            (0, True, PERSON_A, None),
            (1, True, PERSON_A, None),
            (2, False, None, None),
        ]
        assert substrate.asked == [[ALICE_ID, BOB_ID]]

    @pytest.mark.parametrize("block", [None, 90])
    def test_a_long_list_is_split_and_stays_at_one_block(self, block):
        coldkeys = [pubkey_to_ss58("0x" + f"{i:064x}") for i in range(1, 301)]
        substrate = _ContractChain({coldkeys[299]: (True, bytes.fromhex(PERSON_A[2:]))})
        substrate.seed_runtime(
            "NeuronInfoRuntimeApi",
            "get_neurons_lite",
            [_neuron(uid, ALICE_HOT, ck) for uid, ck in enumerate(coldkeys)],
        )
        client = Client(substrate=substrate)
        head = substrate.block
        rows = asyncio.run(client.identity.subnet_personhood(1, PROVIDER, block=block))
        assert [len(asked) for asked in substrate.asked] == [256, 44]
        assert [r["uid"] for r in rows if r["valid"]] == [299]
        # The neurons and both calls to the contract are read at the same block.
        assert substrate.pinned == [f"0x{block or head:064x}"] * 3

    @pytest.mark.parametrize(
        ("person_id", "as_text"),
        [
            pytest.param("0x" + "11" * 32, True, id="one-byte-characters"),
            pytest.param("0x" + "c3a9" * 16, True, id="two-byte-characters"),
            pytest.param("0x" + "ff" * 32, False, id="not-text"),
        ],
    )
    def test_person_id_survives_both_forms_the_codec_returns(self, person_id: str, as_text: bool):
        substrate = _ContractChain({ALICE: (True, bytes.fromhex(person_id[2:]))})
        client = Client(substrate=substrate)
        linked = asyncio.run(client.identity.attestation(PROVIDER, ALICE))
        assert substrate.returned[0].startswith("0x") is not as_text
        assert linked is not None and linked.person_id == person_id

    @pytest.mark.parametrize(
        "coldkey",
        [
            pytest.param(ALICE, id="ss58"),
            pytest.param(ALICE_ID, id="hex"),
            pytest.param(bytes.fromhex(ALICE_ID[2:]), id="bytes"),
        ],
    )
    def test_a_coldkey_is_taken_in_every_form_a_row_read_takes(self, coldkey):
        substrate = _ContractChain({ALICE: (True, bytes.fromhex(PERSON_A[2:]))})
        client = Client(substrate=substrate)
        by_ck = asyncio.run(client.identity.attestations_for_coldkeys(PROVIDER, [coldkey]))
        assert substrate.asked == [[ALICE_ID]]
        assert by_ck[coldkey].person_id == PERSON_A

    @pytest.mark.parametrize("coldkey", ["0x1234", b"\x01" * 31, "not-an-address"])
    def test_a_malformed_coldkey_is_refused_before_the_call(self, coldkey):
        substrate = _ContractChain({})
        client = Client(substrate=substrate)
        with pytest.raises(ValueError):
            asyncio.run(client.identity.attestations_for_coldkeys(PROVIDER, [coldkey]))
        assert substrate.asked == []

    @pytest.mark.parametrize(
        "attester",
        [
            pytest.param(ALICE_ID, id="hex"),
            pytest.param(bytes.fromhex(ALICE_ID[2:]), id="bytes"),
        ],
    )
    def test_a_raw_account_id_still_reads_rows(self, attester):
        substrate = _ContractChain({})
        row = {"person_id": PERSON_B, "expires_at": None, "deposit": 1_000_000}
        substrate.seed("Personhood", "Attestations", [attester, BOB], row)
        substrate.seed_map("Personhood", "Attestations", [((attester, BOB), row)])
        client = Client(substrate=substrate)
        single = asyncio.run(client.identity.attestation(attester, BOB))
        by_ck = asyncio.run(client.identity.attestations_for_coldkeys(attester, [BOB]))
        listed = asyncio.run(client.identity.attester_attestations(attester))
        assert single.person_id == by_ck[BOB].person_id == listed[0]["person_id"] == PERSON_B
        assert substrate.asked == []

    @pytest.mark.parametrize(
        "answer",
        [
            pytest.param((False, b""), id="the-contract-reverted"),
            pytest.param((True, b""), id="no-contract-at-the-address"),
            pytest.param((True, b"\x01" * 20), id="too-short"),
            pytest.param((True, b"\x01" * 64), id="too-long"),
        ],
    )
    def test_a_broken_answer_is_an_error_not_an_unlinked_coldkey(self, answer):
        client = Client(substrate=_ContractChain({BOB: answer}))
        with pytest.raises(ValueError, match="did not answer personOf"):
            asyncio.run(client.identity.attestations_for_coldkeys(PROVIDER, [ALICE, BOB]))

    @pytest.mark.parametrize(
        ("result", "message"),
        [
            pytest.param({"Err": "Other"}, "failed", id="the-node-refused"),
            pytest.param(None, "failed", id="nothing-came-back"),
            pytest.param(_evm_result(OUT_OF_GAS), "OutOfGas", id="out-of-gas"),
            pytest.param(_evm_result(REVERTED), "Reverted", id="reverted"),
            pytest.param(_evm_result(STOPPED), "no Multicall3", id="no-code"),
        ],
    )
    def test_a_failed_call_is_an_error_not_an_unlinked_coldkey(self, result, message):
        substrate = FakeSubstrate()
        substrate.seed_runtime(*ETH_CALL, result)
        client = Client(substrate=substrate)
        with pytest.raises(ValueError, match=message):
            asyncio.run(client.identity.attestation(PROVIDER, ALICE))

    def test_listing_a_contract_is_refused(self):
        client = Client(substrate=FakeSubstrate())
        with pytest.raises(ValueError, match="is a contract"):
            asyncio.run(client.identity.attester_attestations(PROVIDER))


class TestPersonhoodCatalogAndErrors:
    def test_precompile_registered_at_2070_and_encodes_view(self):
        pc = precompiles.get_precompile("personhood")
        assert pc.address == "0x0000000000000000000000000000000000000816"
        fn = pc.function("getAttestation")
        assert fn["stateMutability"] == "view"
        calldata = precompiles.encode_call(fn, [ALICE, BOB])
        assert calldata.startswith("0x")
        assert len(bytes.fromhex(calldata[2:])) == 4 + 64

    def test_error_codes_and_descriptions_registered(self):
        assert NAME_TO_CODE["InvalidPersonId"] is ErrorCode.INVALID_ARGUMENT
        assert NAME_TO_CODE["InvalidExpiry"] is ErrorCode.INVALID_ARGUMENT
        assert NAME_TO_CODE["AttestationNotFound"] is ErrorCode.NOT_FOUND
        for name in ("InvalidPersonId", "InvalidExpiry", "AttestationNotFound"):
            assert DESCRIPTIONS[name].strip()
