"""Unit tests for proof-of-personhood intents, preflights, reads, errors, and precompile catalog."""

from __future__ import annotations

import asyncio

import pytest

from bittensor import Client
from bittensor.balance import Balance
from bittensor.error_descriptions import DESCRIPTIONS
from bittensor.error_map import NAME_TO_CODE, ErrorCode
from bittensor.evm import precompiles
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
