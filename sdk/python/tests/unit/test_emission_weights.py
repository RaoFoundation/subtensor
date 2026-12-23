"""Emission weight vector: pure rules, the intent's plan, the read, and the
``btcli subnets emission`` commands against the in-memory chain."""

from __future__ import annotations

import asyncio
import json

import pytest

from bittensor import emission_weights as ew
from bittensor.cli import context as cli_context
from bittensor.client import Client
from bittensor.intents import SetSubnetEmissionWeights, SetSubnetGammaEmissionWhitelisted
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import (
    EMISSION_ALPHA_ISSUANCE,
    EMISSION_ROOT_TAO,
    EMISSION_WEIGHTS_INFO,
    ROOT_BASELINE_SHARE,
    TAO_WEIGHT,
    dev_wallet,
)
from tests.unit.test_cli_commands import invoke, isolated_cli, wallet_dir  # noqa: F401

ONE = ew.ONE
DEFAULT = ew.default_weights()


# --- pure helpers -----------------------------------------------------------


def test_constants_match_chain():
    assert ew.MAX_OWNER == (ONE * 33) // 100
    assert ew.MAX_BURN_RECYCLE == (ONE * 33) // 100
    assert ew.MAX_VALIDATOR == (ONE * 50) // 100
    assert ew.MIN_MINER == (ONE * 33) // 100
    assert ew.DEFAULT_OWNER == (11796 * ONE) // 65535
    assert sum(DEFAULT) == ONE
    assert DEFAULT[ew.BURN] == DEFAULT[ew.RECYCLE] == 0
    assert DEFAULT[ew.VALIDATOR] == (ONE - ew.DEFAULT_OWNER) // 2
    assert ew.ADJUSTABLE_SLOTS == (ew.BURN, ew.RECYCLE, ew.OWNER, ew.VALIDATOR, ew.MINER)


@pytest.mark.parametrize(
    "raw, expected",
    [
        ("owner", 2),
        ("Validator", 3),
        (" miner ", 4),
        ("3", 3),
        (0, 0),
        (4, 4),
    ],
)
def test_slot_index_accepts_names_and_uids(raw, expected):
    assert ew.slot_index(raw) == expected


@pytest.mark.parametrize("raw", ["gamma", 5, -1, "5"])
def test_slot_index_rejects_unknown(raw):
    with pytest.raises(ValueError, match="slots are"):
        ew.slot_index(raw)


def test_parse_share_forms():
    assert ew.parse_share(0.5) == ew.fraction(1, 2)
    assert ew.parse_share("41%") == ew.fraction(41, 100)
    assert ew.parse_share("0.41") == ew.fraction(41, 100)
    assert ew.parse_share(" 12.5% ") == ew.fraction(125, 1000)
    assert ew.parse_share("1e-1") == ew.fraction(1, 10)
    assert ew.parse_share(12345) == 12345
    assert ew.parse_share("12345") == 12345
    assert ew.parse_share("1.0") == ONE
    assert ew.parse_share("100%") == ONE
    assert ew.parse_share("0") == 0
    assert ew.parse_share("0%") == 0


@pytest.mark.parametrize(
    ("raw", "bound"),
    [
        ("33%", ew.MAX_OWNER),
        ("0.33", ew.MAX_OWNER),
        (0.33, ew.MAX_OWNER),
        ("50%", ew.MAX_VALIDATOR),
        ("0.5", ew.MAX_VALIDATOR),
        (0.5, ew.MAX_VALIDATOR),
        ("33%", ew.MIN_MINER),
    ],
)
def test_parse_share_lands_exactly_on_chain_bounds(raw, bound):
    # The chain's bounds are floor(ONE * n / d); every spelling of the documented
    # inclusive maxima must parse to exactly that value, never one part above.
    assert ew.parse_share(raw) == bound


@pytest.mark.parametrize(
    "pinned",
    [
        # owner at its inclusive maximum, miner absorbs the rest
        {"owner": "33%", "validator": "34%"},
        {"owner": "0.33", "validator": "0.34"},
        {"owner": 0.33, "validator": 0.34},
        # validator at its inclusive maximum
        {"owner": "17%", "validator": "50%"},
        {"owner": "0.17", "validator": "0.5"},
        # miner exactly at its inclusive minimum (validator absorbs the rounding ulps)
        {"owner": "18%", "miner": "33%"},
        {"owner": 0.18, "miner": 0.33},
    ],
)
def test_documented_bounds_pass_validation_in_every_spelling(pinned):
    rules = ew.Rules()
    weights = ew.renormalize(
        ew.default_weights(),
        {slot: ew.parse_share(value) for slot, value in pinned.items()},
    )
    assert ew.validate(weights, rules) == [], pinned


@pytest.mark.parametrize("raw", ["1.5", "150%", "-0.1", -5, ONE + 1, "abc", "", True])
def test_parse_share_rejects_out_of_range(raw):
    with pytest.raises(ValueError):
        ew.parse_share(raw)


def test_format_share():
    assert ew.format_share(ONE) == "100.00%"
    assert ew.format_share(ONE // 2) == "50.00%"
    assert ew.format_share(0) == "0.00%"


def test_merge_keeps_omitted_slots_including_burn_and_recycle():
    current = [7, 9, 10, 20, 30]
    merged = ew.merge(current, {"owner": 11})
    assert merged == [7, 9, 11, 20, 30]
    assert ew.merge(current, {3: 1, "miner": 2}) == [7, 9, 10, 1, 2]


def test_renormalize_scales_untouched_slots_proportionally():
    owner = ew.parse_share("10%")
    out = ew.renormalize(DEFAULT, {"owner": owner})
    assert sum(out) == ONE
    assert out[ew.OWNER] == owner
    assert out[ew.BURN] == out[ew.RECYCLE] == 0
    # Validator and miner were (within a part) equal and stay so; miner absorbs rounding.
    assert abs(out[ew.VALIDATOR] - out[ew.MINER]) <= 4
    assert out[ew.VALIDATOR] > DEFAULT[ew.VALIDATOR]


def test_renormalize_keeps_two_pinned_and_fills_the_third():
    out = ew.renormalize(DEFAULT, {"owner": ONE // 10, "validator": ONE // 2})
    assert out == [0, 0, ONE // 10, ONE // 2, ONE - ONE // 10 - ONE // 2]


def test_renormalize_rejects_overflow_and_incomplete_pin():
    with pytest.raises(ValueError, match="exceed 100%"):
        ew.renormalize(DEFAULT, {"owner": ONE, "validator": 1})
    with pytest.raises(ValueError, match="not 100%"):
        ew.renormalize(
            DEFAULT,
            {
                "burn": 0,
                "recycle": 0,
                "owner": 1,
                "validator": 1,
                "miner": 1,
            },
        )


def test_absorb_rounding_tops_up_the_miner_slot():
    floored = [0, 0, ew.parse_share("18%"), ew.parse_share("41%"), ew.parse_share("41%")]
    assert sum(floored) == ONE - 1
    assert ew.absorb_rounding(floored) == [*floored[:4], floored[4] + 1]
    assert ew.renormalize(DEFAULT, dict(zip(ew.SLOT_NAMES, floored))) == ew.absorb_rounding(floored)
    gamma = ew.parse_share("10%")
    with_gamma = [0, 0, ew.parse_share("18%"), ew.parse_share("31%"), ew.parse_share("41%")]
    assert sum(ew.absorb_rounding(with_gamma, gamma)) + gamma == ONE
    # A gap larger than rounding stays for validate() to report, and the miner
    # slot never goes below zero.
    short = [0, 0, ew.parse_share("18%"), ew.parse_share("41%"), ew.parse_share("40%")]
    assert ew.absorb_rounding(short) == short
    assert ew.absorb_rounding([0, 0, ONE, 5, 5]) == [0, 0, ONE, 5, 5]


def test_renormalize_accepts_nonzero_burn_and_rescales_the_rest():
    burn = ew.parse_share("10%")
    out = ew.renormalize(DEFAULT, {"burn": burn})
    assert sum(out) == ONE
    assert out[ew.BURN] == burn
    assert out[ew.RECYCLE] == 0
    assert ew.validate(out) == []


def test_renormalize_splits_evenly_when_free_slots_are_zero():
    out = ew.renormalize([0, 0, ONE, 0, 0], {"owner": ONE // 2})
    assert sum(out) == ONE
    # Burn, recycle, validator and miner were all zero: remaining is split evenly.
    free = [out[ew.BURN], out[ew.RECYCLE], out[ew.VALIDATOR], out[ew.MINER]]
    assert max(free) - min(free) <= 1


def test_gamma_shares_count_toward_the_sum():
    gamma = ew.parse_share("10%")
    rules = ew.Rules(gamma_share=gamma)
    out = ew.renormalize(DEFAULT, {"owner": ew.parse_share("18%")}, gamma)
    assert sum(out) == ONE - gamma
    assert ew.validate(out, rules) == []
    (violation,) = ew.validate(DEFAULT, rules)
    assert violation.error == "EmissionWeightsDoNotSumToOne"
    assert "the five slots and the gamma shares (10.00%) sum to 110.000000%" in violation.message
    rows = {name: why for name, _, why in rules.table()}
    assert "all five slots and the gamma shares (10.00%) add up" in rows["sum"]


def test_validate_gamma_names_each_rule():
    five = ew.fraction(5, 100)
    rules = ew.Rules(gamma_targets={2: True, 3: False})

    def errors(shares, rules=rules):
        return [violation.error for violation in ew.validate_gamma(1, shares, rules)]

    assert errors({2: five}) == []
    assert errors({2: ew.MAX_GAMMA}) == []
    assert errors({1: five}) == ["InvalidValue"]
    assert errors({9: five}) == ["GammaEmissionTargetNotWhitelisted"]
    assert errors({3: five}) == ["GammaDisabled"]
    assert errors({2: ew.MAX_GAMMA + 1}) == ["GammaEmissionAboveMaximum"]
    many = {target: 1 for target in range(2, 3 + ew.MAX_GAMMA_SHARES)}
    assert errors(many, ew.Rules()) == ["TooManyGammaShares"]
    leased = ew.Rules(gamma_targets={2: True}, leased=True)
    assert errors({2: five}, leased) == ["GammaEmissionNotSettableOnLeasedSubnet"]
    assert list(ew.merge_gamma({3: five, 5: five}, {5: 0, 2: 1}).items()) == [(2, 1), (3, five)]
    # Multi-digit netuids must be ordered numerically (28 < 117), not
    # lexicographically as JSON object keys ("117" < "28"), or the chain
    # rejects the split with EmissionSlotsNotAscending.
    assert list(ew.merge_gamma({117: 1, 28: 2}, {94: 3, 53: 4}).items()) == [
        (28, 2),
        (53, 4),
        (94, 3),
        (117, 1),
    ]


def test_validate_accepts_default_and_names_each_rule():
    rules = ew.Rules(min_validator=ew.parse_share("2.2%"))
    assert ew.validate(DEFAULT, rules) == []

    def errors(weights, rules=rules):
        return [violation.error for violation in ew.validate(weights, rules)]

    assert errors([1, 0, *DEFAULT[2:]]) == ["EmissionWeightsDoNotSumToOne"]
    # Burn/recycle above the former 33% combined cap, and miner below the former
    # 33% floor, are allowed so teams can burn miner emission.
    over_former_cap = [
        ew.MAX_BURN_RECYCLE + 1,
        0,
        0,
        ew.parse_share("34%"),
        ONE - (ew.MAX_BURN_RECYCLE + 1) - ew.parse_share("34%"),
    ]
    assert ew.validate(over_former_cap, rules) == []
    high_burn = [
        ew.parse_share("40%"),
        0,
        0,
        ew.parse_share("34%"),
        ONE - ew.parse_share("40%") - ew.parse_share("34%"),
    ]
    assert ew.validate(high_burn, rules) == []
    assert "OwnerEmissionAboveMaximum" in errors(
        ew.renormalize(DEFAULT, {"owner": ew.parse_share("34%")})
    )
    assert "ValidatorEmissionAboveMaximum" in errors(
        ew.renormalize(DEFAULT, {"validator": ew.parse_share("51%")})
    )
    assert errors(ew.renormalize(DEFAULT, {"validator": ew.parse_share("1%")})) == [
        "ValidatorEmissionTooLowToPreserveRoot"
    ]
    assert errors([0, 0, 0, 0, ONE]) == ["ValidatorEmissionTooLowToPreserveRoot"]
    # With no root stake there is nothing to preserve: even V = 0 passes.
    assert errors([0, 0, 0, 0, ONE], ew.Rules()) == []
    low_miner = [0, 0, ew.MAX_OWNER, ew.MAX_VALIDATOR, ONE - ew.MAX_OWNER - ew.MAX_VALIDATOR]
    assert ew.validate(low_miner, rules) == []
    assert errors([0, 0, 0, ONE // 2, ONE // 2]) == ["EmissionWeightsDoNotSumToOne"]


def test_validate_lease_floor_only_on_lease_created_subnets():
    low_owner = ew.renormalize(DEFAULT, {"owner": ew.parse_share("5%")})
    assert ew.validate(low_owner, ew.Rules()) == []
    leased = ew.Rules(min_owner=ew.DEFAULT_OWNER, created_via_lease=True)
    violations = ew.validate(low_owner, leased)
    assert [v.error for v in violations] == ["LeasedSubnetOwnerCutBelowMinimum"]
    assert "lease" in violations[0].message


def test_root_preservation_helpers_match_sn4_numbers():
    # Mainnet SN4-like: 5.443M TAO on root, 6.457M alpha issued, TaoWeight 18%, V0 = 41%.
    root_tao, issuance, tao_weight = 5_443_000e9, 6_457_000e9, 0.18
    baseline = ew.baseline_root_share(tao_weight, root_tao, issuance)
    assert baseline == pytest.approx(0.0540, abs=1e-4)
    # A subnet still on the default vector earns exactly the baseline.
    validator = ew.share_to_float(DEFAULT[ew.VALIDATOR])
    assert ew.root_emission_share(validator, tao_weight, root_tao, issuance) == pytest.approx(
        baseline
    )
    # The validator share must exceed the baseline itself: the chain pays root
    # ``min(V, r)`` off the top, so V <= r leaves alpha validators nothing.
    floor = ew.validator_floor(tao_weight, root_tao, issuance)
    assert floor == pytest.approx(baseline)
    baseline_parts = int(baseline * ONE)
    assert ew.min_validator_parts(baseline_parts) == baseline_parts + 1
    assert ew.min_validator_parts(ONE) == ONE
    # Whatever the owner sets, root is paid the baseline, capped at the slot.
    paid = ew.root_share_paid
    assert paid(ew.parse_share("30%"), baseline_parts) == pytest.approx(baseline)
    assert paid(ew.parse_share("5%"), baseline_parts) == pytest.approx(0.05)
    assert paid(ew.parse_share("5.5%"), baseline_parts) == pytest.approx(baseline)
    # The baseline moves with the global knob and the A/T ratio, never with V.
    assert ew.baseline_root_share(0.36, root_tao, issuance) > baseline
    assert ew.baseline_root_share(tao_weight, root_tao, 10 * issuance) < baseline
    # Nothing to preserve without root stake; no issuance means root earns V0.
    assert ew.validator_floor(tao_weight, 0, issuance) == 0.0
    assert ew.validator_floor(tao_weight, root_tao, 0) == pytest.approx(validator)
    assert ew.root_emission_share(validator, tao_weight, 0, 0) == 0.0


def test_preview_reports_vectors_and_root_shares():
    root_tao, issuance, tao_weight = 5_443_000 * 10**9, 6_457_000 * 10**9, 0.18
    baseline_parts = int(ew.baseline_root_share(tao_weight, root_tao, issuance) * ONE)
    baseline = ew.share_to_float(baseline_parts)
    after = ew.renormalize(DEFAULT, {"validator": ew.parse_share("30%")})
    preview = ew.preview(
        DEFAULT,
        after,
        baseline_parts=baseline_parts,
        global_tao_weight=tao_weight,
        root_tao=root_tao,
        alpha_issuance=issuance,
    )
    assert preview["before"]["weights"] == DEFAULT
    assert preview["after"]["weights"] == after
    assert preview["after"]["shares"]["validator"] == pytest.approx(0.30)
    assert preview["changed"] == ["owner", "validator", "miner"] or set(preview["changed"]) <= {
        "owner",
        "validator",
        "miner",
    }
    root = preview["root"]
    assert root["baseline_share"] == baseline
    # Root is paid the baseline before and after; validators get what is left.
    assert root["share_before"] == pytest.approx(baseline)
    assert root["share_after"] == pytest.approx(baseline)
    assert root["validators_before"] == pytest.approx(0.41 - baseline, abs=1e-4)
    assert root["validators_after"] == pytest.approx(0.30 - baseline)
    assert (root["capped_before"], root["capped_after"]) == (False, False)
    assert root["validator_floor"] == baseline
    assert root["global_tao_weight"] == tao_weight
    assert (root["root_tao"], root["alpha_issuance"]) == (root_tao, issuance)

    # Too low: the preview says so instead of guessing.
    too_low = ew.preview(
        DEFAULT,
        ew.renormalize(DEFAULT, {"validator": ew.parse_share("5%")}),
        baseline_parts=baseline_parts,
        global_tao_weight=tao_weight,
        root_tao=root_tao,
        alpha_issuance=issuance,
    )
    assert too_low["root"]["share_after"] is None
    assert too_low["root"]["validators_after"] is None
    assert too_low["root"]["capped_after"] is False

    # Capped: the baseline has grown past a slot that was fine when it was set.
    capped = ew.preview(
        ew.renormalize(DEFAULT, {"validator": ew.parse_share("5%")}),
        ew.renormalize(DEFAULT, {"validator": ew.parse_share("5.5%")}),
        baseline_parts=baseline_parts,
        global_tao_weight=tao_weight,
        root_tao=root_tao,
        alpha_issuance=issuance,
    )
    assert capped["root"]["capped_before"] is True
    assert capped["root"]["share_before"] == pytest.approx(0.05)
    assert capped["root"]["validators_before"] == pytest.approx(0.0)
    assert capped["root"]["capped_after"] is False
    assert capped["root"]["share_after"] == pytest.approx(baseline)
    assert capped["root"]["validators_after"] == pytest.approx(0.055 - baseline)


def test_rate_limit_status():
    status = ew.rate_limit_status(0, 1_000)
    assert status["owner_can_change_now"] and status["next_allowed_block"] == 1_000
    status = ew.rate_limit_status(900, 1_000)
    assert status == {
        "limit_blocks": 50_400,
        "last_change_block": 900,
        "next_allowed_block": 51_300,
        "blocks_until_allowed": 50_300,
        "owner_can_change_now": False,
    }
    assert ew.rate_limit_status(900, 51_300)["owner_can_change_now"]


def test_rules_limits_and_table_cover_every_slot():
    rules = ew.Rules(
        min_validator=ew.parse_share("2.2%"), min_owner=ew.DEFAULT_OWNER, created_via_lease=True
    )
    limits = rules.limits()
    assert list(limits) == ["burn", "recycle", "owner", "validator", "miner", "gamma"]
    assert limits["gamma"]["max_parts"] == ew.MAX_GAMMA and "at most 16" in limits["gamma"]["why"]
    assert limits["owner"]["min_parts"] == ew.DEFAULT_OWNER and "lease" in limits["owner"]["why"]
    assert limits["validator"]["min"] == pytest.approx(0.022)
    assert limits["validator"]["max_parts"] == ew.MAX_VALIDATOR
    assert limits["miner"]["min_parts"] == 0
    assert limits["miner"]["max_parts"] == ONE
    rows = {name: rule for name, rule, _ in rules.table()}
    assert rows["burn"] == "0.00% to 100.00%" and rows["recycle"] == "0.00% to 100.00%"
    assert "burn+recycle" not in rows
    assert rows["owner"] == "18.00% to 33.00%"
    assert rows["validator"] == "2.2000% to 50.0000%"
    assert rows["miner"] == "0.00% to 100.00%"
    assert rows["sum"] == "= 100%"
    assert rows["gamma"] == "0.00% to 10.00%"
    assert limits["burn"]["max_parts"] == ONE
    # No floor: validator is only capped, owner starts at 0.
    rows = {name: rule for name, rule, _ in ew.Rules().table()}
    assert rows["validator"] == "<= 50.0000%" and rows["owner"] == "0.00% to 33.00%"
    assert ew.Rules().limits()["validator"]["min"] is None


# --- intent -----------------------------------------------------------------


ROOT_TAO = EMISSION_ROOT_TAO
ALPHA_ISSUANCE = EMISSION_ALPHA_ISSUANCE
GLOBAL_TAO_WEIGHT = ew.share_to_float(TAO_WEIGHT)
#: Root's baseline share as the runtime API reports it for the fixture (~1.74%).
BASELINE = ew.share_to_float(ROOT_BASELINE_SHARE)
#: Lowest validator share the chain accepts: one part above the baseline.
MIN_VALIDATOR = ew.min_validator_parts(ROOT_BASELINE_SHARE)
DEFAULT_VALIDATOR_SHARE = ew.share_to_float(DEFAULT[ew.VALIDATOR])
RATE_LIMIT_KEY = {"OwnerHyperparamUpdate": [1, "EmissionWeights"]}


def _client() -> tuple[Client, FakeSubstrate]:
    fake = FakeSubstrate()
    fake.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", EMISSION_WEIGHTS_INFO)
    fake.seed("SubtensorModule", "TaoWeight", [], TAO_WEIGHT)
    fake.seed("SubtensorModule", "SubnetTAO", [0], ROOT_TAO)
    fake.seed("SubtensorModule", "SubnetAlphaIn", [1], 0)
    fake.seed("SubtensorModule", "SubnetAlphaOut", [1], ALPHA_ISSUANCE)
    fake.seed("Swap", "BalancerAlphaReservoir", [1], 0)
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], 0)
    return Client("local", substrate=fake), fake


def test_fixture_baseline_matches_the_pure_formula():
    # The runtime payload in the harness is derived by hand; keep it honest.
    pure = ew.baseline_root_share(GLOBAL_TAO_WEIGHT, ROOT_TAO, ALPHA_ISSUANCE)
    assert pytest.approx(pure, rel=1e-9) == BASELINE
    assert pytest.approx(0.0174, abs=1e-4) == BASELINE


#: The live floor as the CLI prints it: the validator share must be *above* this
#: (1.7407% with the fixture's 5.27% global weight), i.e. at least MIN_VALIDATOR.
FLOOR_TEXT = ew.format_share(MIN_VALIDATOR - 1, 4)
#: The lowest accepted share as the rule table prints it.
MIN_VALIDATOR_TEXT = ew.format_share(MIN_VALIDATOR, 4)


def test_intent_normalises_slots_and_shares():
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner", "3"], values=["10%", 0.45])
    assert intent.slots == [2, 3]
    assert intent.values == [ew.parse_share("10%"), ew.parse_share(0.45)]
    assert "owner=10.00%" in intent.summary()


@pytest.mark.parametrize(
    "kwargs, match",
    [
        ({"slots": ["owner"], "values": []}, "pair up"),
        ({"slots": [], "values": []}, "at least one"),
        ({"slots": ["owner", 2], "values": [1, 2]}, "at most once"),
        ({"slots": ["gamma"], "values": [1]}, "slots are"),
        ({"slots": [], "values": [], "gamma": {"x": "5%"}}, "not a netuid"),
        ({"slots": [], "values": [], "gamma": {70000: "5%"}}, "not a netuid"),
        ({"slots": [], "values": [], "gamma": {3.7: "5%"}}, "not a netuid"),
        ({"slots": [], "values": [], "gamma": {"3": "5%", 3: "1%"}}, "at most once"),
    ],
)
def test_intent_rejects_malformed_input(kwargs, match):
    with pytest.raises(ValueError, match=match):
        SetSubnetEmissionWeights(netuid=1, **kwargs)


def test_intent_accepts_nonzero_burn():
    intent = SetSubnetEmissionWeights(netuid=1, slots=["burn"], values=["10%"], renormalize=True)
    assert intent.slots == [0]
    assert intent.values == [ew.parse_share("10%")]
    assert "burn=10.00%" in intent.summary()


def test_intent_plan_renormalizes_and_reports_root_baseline():
    client, _ = _client()
    intent = SetSubnetEmissionWeights(
        netuid=1, slots=["validator"], values=["30%"], renormalize=True
    )
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert plan.ok, plan.violations
    assert any("validator 41.00%" in line and "validator 30.00%" in line for line in plan.effects)
    validators_before = ew.share_to_float(DEFAULT[ew.VALIDATOR]) - BASELINE
    assert any(
        f"root keeps its baseline {BASELINE * 100:.4f}% of this subnet's emission" in line
        and f"alpha validators get {validators_before * 100:.4f}% -> {(0.30 - BASELINE) * 100:.4f}%"
        in line
        for line in plan.effects
    ), plan.effects
    # The structured preview rides along for --json consumers.
    assert plan.preview["after"]["weights"][ew.VALIDATOR] == ew.parse_share("30%")
    assert plan.preview["root"]["share_after"] == pytest.approx(BASELINE)
    assert plan.preview["root"]["baseline_share"] == pytest.approx(BASELINE)
    assert plan.preview["root"]["validators_after"] == pytest.approx(0.30 - BASELINE)
    assert plan.preview["root"]["capped_after"] is False
    assert plan.preview["rate_limit"]["owner_can_change_now"] is True
    assert plan.preview["limits"]["validator"]["min_parts"] == MIN_VALIDATOR
    assert plan.to_dict()["preview"] == plan.preview

    # At or below the live baseline the plan is blocked before signing.
    too_low = SetSubnetEmissionWeights(
        netuid=1, slots=["validator"], values=["1%"], renormalize=True
    )
    plan = asyncio.run(client.plan(too_low, dev_wallet()))
    assert not plan.ok
    assert plan.violations[0].startswith("ValidatorEmissionTooLowToPreserveRoot")
    assert f"must be above {FLOOR_TEXT}" in plan.violations[0]
    assert any("validators would get nothing (the chain rejects)" in e for e in plan.effects)

    # One part above the baseline is the lowest the chain takes.
    lowest = SetSubnetEmissionWeights(
        netuid=1, slots=["validator"], values=[MIN_VALIDATOR], renormalize=True
    )
    plan = asyncio.run(client.plan(lowest, dev_wallet()))
    assert plan.ok, plan.violations
    assert plan.preview["root"]["share_after"] == pytest.approx(BASELINE)
    assert plan.preview["root"]["validators_after"] == pytest.approx(0.0, abs=1e-12)


def test_intent_plan_blocks_on_chain_rules():
    client, _ = _client()
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["40%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok
    assert plan.violations[0].startswith("OwnerEmissionAboveMaximum")

    verbatim = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"])
    plan = asyncio.run(client.plan(verbatim, dev_wallet()))
    assert [v.split(":")[0] for v in plan.violations] == ["EmissionWeightsDoNotSumToOne"]


def test_intent_accepts_percentages_that_add_up_to_100():
    client, fake = _client()
    shares = ["0", "0", "18%", "41%", "41%"]
    for renormalize in (False, True):
        intent = SetSubnetEmissionWeights(
            netuid=1, slots=list(ew.SLOT_NAMES), values=shares, renormalize=renormalize
        )
        assert "renormalizing" not in intent.summary()
        plan = asyncio.run(client.plan(intent, dev_wallet()))
        assert plan.ok, plan.violations
        split = asyncio.run(intent.build(fake, dev_wallet())).params["split"]
        assert sum(share for _, share in split) == ONE


def test_intent_plan_blocks_inside_the_owner_rate_limit():
    client, fake = _client()
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block - 10)
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok
    (block,) = plan.violations
    assert f"block {fake.block - 10}" in block
    assert f"block {fake.block - 10 + 50_400:,}" in block and "root is exempt" in block
    assert plan.preview["rate_limit"]["blocks_until_allowed"] == 50_390

    # The window has passed: allowed again.
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block - 50_400)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert plan.ok, plan.violations


def test_intent_plan_blocks_a_signer_who_is_not_the_owner():
    client, fake = _client()
    alice = dev_wallet()
    bob = dev_wallet("//Bob", "//Bob//hot").coldkey.ss58_address
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)

    fake.seed("SubtensorModule", "SubnetOwner", [1], bob)
    plan = asyncio.run(client.plan(intent, alice))
    assert not plan.ok
    (block,) = plan.violations
    assert alice.coldkey.ss58_address in block and bob in block
    assert "is not the owner of subnet 1" in block and "root through sudo" in block

    fake.seed("SubtensorModule", "SubnetOwner", [1], alice.coldkey.ss58_address)
    plan = asyncio.run(client.plan(intent, alice))
    assert plan.ok, plan.violations


def test_intent_plan_blocks_a_call_built_on_another_split(monkeypatch):
    # Root changes the split between building the call and previewing it.
    client, fake = _client()
    weights = [ew.parse_share(share) for share in ("5%", 0, "18%", "36%", "41%")]
    changed = {**EMISSION_WEIGHTS_INFO, "weights": ew.absorb_rounding(weights)}
    build = SetSubnetEmissionWeights.build

    async def build_then_root_changes(self, substrate, wallet):
        call = await build(self, substrate, wallet)
        fake.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", changed)
        return call

    monkeypatch.setattr(SetSubnetEmissionWeights, "build", build_then_root_changes)
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok
    assert plan.violations == [
        "the emission split of subnet 1 changed after this call was built, so the call no "
        "longer matches this preview; prepare it again"
    ]


def test_intent_plan_names_a_missing_subnet():
    client, fake = _client()
    fake.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", None)
    intent = SetSubnetEmissionWeights(netuid=9, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok and "subnet 9 does not exist" in plan.violations[0]


def test_root_subnet_has_no_emission_vector():
    # The runtime API answers for the root subnet too (the _client default seeds it).
    client, _ = _client()
    assert asyncio.run(client.read("subnet_emission_weights", netuid=0)) is None
    intent = SetSubnetEmissionWeights(netuid=0, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok
    assert plan.violations == ["subnet 0 does not exist or has no emission vector"]


FIVE_SLOTS = ["Burn", "Recycle", "Owner", "Validator", "Miner"]


def test_intent_build_sends_full_vector_when_renormalizing():
    _, fake = _client()
    owner = ew.parse_share("10%")
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    call = asyncio.run(intent.build(fake, dev_wallet()))
    assert (call.module, call.function) == ("AdminUtils", "sudo_set_subnet_emission_weights_v2")
    split = call.params["split"]
    assert [slot for slot, _ in split] == FIVE_SLOTS
    assert split[2] == ("Owner", owner)
    assert sum(share for _, share in split) == ONE

    sparse = SetSubnetEmissionWeights(netuid=1, slots=["miner", "owner"], values=[ONE // 2, 1])
    split = asyncio.run(sparse.build(fake, dev_wallet())).params["split"]
    assert split[2] == ("Owner", 1) and split[4] == ("Miner", ONE // 2)


#: The fixture subnet after its owner gave 10% of its emission, from the validator
#: slot, to subnet 2's gamma.
GAMMA_SHARE = ew.parse_share("10%")
GAMMA_WEIGHTS = ew.merge(
    EMISSION_WEIGHTS_INFO["weights"],
    {"validator": EMISSION_WEIGHTS_INFO["validator"] - GAMMA_SHARE},
)


def _seed_gamma_share(fake: FakeSubstrate) -> None:
    info = dict(EMISSION_WEIGHTS_INFO, weights=GAMMA_WEIGHTS, validator=GAMMA_WEIGHTS[ew.VALIDATOR])
    fake.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", info)
    fake.seed("SubtensorModule", "SubnetGammaEmission", [1], [(2, GAMMA_SHARE)])
    fake.seed("SubtensorModule", "SubnetGammaEmissionWhitelisted", [2], True)
    fake.seed("SubtensorModule", "SubnetGammaEnabled", [2], True)


def test_intent_counts_the_gamma_shares_in_the_sum():
    client, fake = _client()
    _seed_gamma_share(fake)
    owner = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(owner, dev_wallet()))
    assert plan.ok, plan.violations
    assert sum(plan.preview["after"]["weights"]) == ONE - GAMMA_SHARE
    split = asyncio.run(owner.build(fake, dev_wallet())).params["split"]
    assert sum(share for _, share in split[:5]) == ONE - GAMMA_SHARE

    # A verbatim update that keeps the sum passes; one that fills 100% alone does not.
    moved = SetSubnetEmissionWeights(
        netuid=1,
        slots=["validator", "miner"],
        values=[GAMMA_WEIGHTS[ew.VALIDATOR] + 1, GAMMA_WEIGHTS[ew.MINER] - 1],
    )
    plan = asyncio.run(client.plan(moved, dev_wallet()))
    assert plan.ok, plan.violations
    full = SetSubnetEmissionWeights(
        netuid=1, slots=["validator"], values=[EMISSION_WEIGHTS_INFO["validator"]]
    )
    plan = asyncio.run(client.plan(full, dev_wallet()))
    assert [v.split(":")[0] for v in plan.violations] == ["EmissionWeightsDoNotSumToOne"]
    assert "and the gamma shares (10.00%)" in plan.violations[0]


def test_intent_sorts_multi_digit_gamma_targets_numerically():
    """Gamma slots in sudo_set_subnet_emission_weights_v2 must be sorted by numeric
    netuid (e.g. 28 before 117), not lexicographically ("117" before "28"), or
    the chain rejects the call with EmissionSlotsNotAscending."""
    _, fake = _client()
    intent = SetSubnetEmissionWeights(
        netuid=1,
        slots=["burn"],
        values=["0%"],
        renormalize=True,
        gamma={117: "1%", 28: "2%", 94: "1%", 53: "1%"},
    )
    split = asyncio.run(intent.build(fake, dev_wallet())).params["split"]
    gamma_netuids = [slot["Gamma"]["netuid"] for slot, _ in split[5:]]
    assert gamma_netuids == [28, 53, 94, 117]


def test_a_runtime_with_the_v2_method_gives_the_split_in_one_call():
    client, fake = _client()
    fake.missing_storage.add(("SubtensorModule", "SubnetGammaEmission"))
    info = dict(EMISSION_WEIGHTS_INFO, weights=GAMMA_WEIGHTS, validator=GAMMA_WEIGHTS[ew.VALIDATOR])
    info["gamma_shares"] = [(2, GAMMA_SHARE)]
    fake.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights_v2", info)
    fake.seed("SubtensorModule", "SubnetGammaEmissionWhitelisted", [2], True)
    fake.seed("SubtensorModule", "SubnetGammaEnabled", [2], True)
    read = asyncio.run(client.read("subnet_emission_weights", netuid=1))
    assert read.gamma_shares == {2: GAMMA_SHARE}

    owner = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(owner, dev_wallet()))
    assert plan.ok, plan.violations
    split = asyncio.run(owner.build(fake, dev_wallet())).params["split"]
    assert sum(share for _, share in split[:5]) == ONE - GAMMA_SHARE


def test_a_missing_subnet_is_reported_without_reading_the_gamma_shares():
    # A runtime from before gamma has the first method and no such storage item.
    client, fake = _client()
    fake.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", None)
    fake.missing_storage.add(("SubtensorModule", "SubnetGammaEmission"))
    assert asyncio.run(client.read("subnet_emission_weights", netuid=9)) is None
    intent = SetSubnetEmissionWeights(netuid=9, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok and "subnet 9 does not exist" in plan.violations[0]


def _seed_gamma_targets(fake: FakeSubstrate) -> None:
    """Root whitelisted subnets 2 and 3, gamma enabled, and 4, gamma disabled."""
    for netuid, on in ((2, True), (3, True), (4, False)):
        fake.seed("SubtensorModule", "SubnetGammaEmissionWhitelisted", [netuid], True)
        fake.seed("SubtensorModule", "SubnetGammaEnabled", [netuid], on)


def test_intent_sends_the_whole_split():
    client, fake = _client()
    _seed_gamma_share(fake)
    _seed_gamma_targets(fake)
    five = ew.parse_share("5%")
    add = SetSubnetEmissionWeights(
        netuid=1, slots=[], values=[], renormalize=True, gamma={"3": "5%"}
    )
    assert add.touches_netuids() == [1, 3]
    assert SetSubnetEmissionWeights(
        netuid=1, slots=[], values=[], gamma={1: "5%", 3: "1%"}
    ).touches_netuids() == [1, 3]
    assert "gamma:3=5.00%" in add.summary()
    plan = asyncio.run(client.plan(add, dev_wallet()))
    assert plan.ok, plan.violations
    split = asyncio.run(add.build(fake, dev_wallet())).params["split"]
    assert split[5:] == [({"Gamma": {"netuid": 2}}, GAMMA_SHARE), ({"Gamma": {"netuid": 3}}, five)]
    assert sum(share for _, share in split) == ONE

    remove = SetSubnetEmissionWeights(netuid=1, slots=[], values=[], renormalize=True, gamma={2: 0})
    split = asyncio.run(remove.build(fake, dev_wallet())).params["split"]
    assert [slot for slot, _ in split] == FIVE_SLOTS
    assert sum(share for _, share in split) == ONE
    plan = asyncio.run(client.plan(remove, dev_wallet()))
    assert plan.ok, plan.violations
    assert "removed gamma shares: their unconverted alpha goes to the miners" in plan.effects

    same = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    split = asyncio.run(same.build(fake, dev_wallet())).params["split"]
    assert split[5:] == [({"Gamma": {"netuid": 2}}, GAMMA_SHARE)]
    # The chain checks every gamma share in the split, kept ones too.
    fake.seed("SubtensorModule", "SubnetGammaEnabled", [2], False)
    plan = asyncio.run(client.plan(same, dev_wallet()))
    assert any("subnet 2 has gamma disabled" in v for v in plan.violations), plan.violations
    # A dissolving subnet leaves the whitelist before its shares are removed.
    fake.seed("SubtensorModule", "SubnetGammaEmissionWhitelisted", [2], False)
    plan = asyncio.run(client.plan(same, dev_wallet()))
    assert any(
        "subnet 2 is not whitelisted for gamma emission, so a split cannot name it; set gamma:2 "
        "to 0" in v
        for v in plan.violations
    ), plan.violations

    fake.seed("SubtensorModule", "SubnetUidToLeaseId", [1], 7)
    plan = asyncio.run(client.plan(add, dev_wallet()))
    assert any(v.startswith("GammaEmissionNotSettableOnLeasedSubnet") for v in plan.violations)


def test_whitelist_removal_acts_on_all_subnets():
    assert not SetSubnetGammaEmissionWhitelisted(netuid=3, whitelisted=True).affects_all_subnets()
    assert SetSubnetGammaEmissionWhitelisted(netuid=3, whitelisted=False).affects_all_subnets()


# --- read -------------------------------------------------------------------


def test_read_decodes_runtime_payload():
    client, _ = _client()
    info = asyncio.run(client.read("subnet_emission_weights", netuid=1))
    assert info.weights == EMISSION_WEIGHTS_INFO["weights"]
    assert info.shares["owner"] == pytest.approx(0.18, abs=1e-4)
    assert info.global_tao_weight == pytest.approx(0.0527, abs=1e-4)
    assert (info.root_tao, info.alpha_issuance) == (ROOT_TAO, ALPHA_ISSUANCE)
    assert info.root_share == pytest.approx(0.0174, abs=1e-4)
    assert info.baseline_root_share == pytest.approx(info.root_share)
    assert info.validator_share_after_root == pytest.approx(0.41 - BASELINE, abs=1e-4)
    assert info.root_capped is False
    assert info.min_validator == MIN_VALIDATOR
    assert info.rules().min_validator == MIN_VALIDATOR
    assert not info.rules().created_via_lease
    assert info.block == 100 and info.last_change_block == 0
    assert info.rate_limit()["owner_can_change_now"] is True
    assert info.gamma_share == 0


def test_read_sums_the_gamma_shares():
    client, fake = _client()
    _seed_gamma_share(fake)
    info = asyncio.run(client.read("subnet_emission_weights", netuid=1))
    assert info.gamma_share == GAMMA_SHARE
    assert info.rules().gamma_share == GAMMA_SHARE


def test_read_lists_gamma_shares_targets_and_lease():
    client, fake = _client()
    _seed_gamma_share(fake)
    _seed_gamma_targets(fake)
    fake.seed("SubtensorModule", "SubnetUidToLeaseId", [1], 7)
    info = asyncio.run(client.read("subnet_emission_weights", netuid=1))
    assert info.gamma_shares == {2: GAMMA_SHARE}
    assert info.gamma_targets == {2: True, 3: True, 4: False}
    assert info.leased and info.rules().leased


# --- CLI --------------------------------------------------------------------


SHOW_FIELDS = [
    "netuid",
    "block",
    "weights",
    "shares",
    "gamma_share",
    "gamma_shares",
    "gamma_targets",
    "global_tao_weight",
    "root_share",
    "baseline_root_share",
    "validator_share_after_root",
    "root_capped",
    "root_tao",
    "alpha_issuance",
    "min_validator",
    "created_via_lease",
    "leased",
    "limits",
    "rate_limit",
]


@pytest.fixture()
def emission_cli(isolated_cli, monkeypatch) -> FakeSubstrate:  # noqa: F811
    client, fake = _client()
    fake.seed_default("System", "Account", {"data": {"free": 10**18, "reserved": 0, "frozen": 0}})
    monkeypatch.setattr(cli_context, "Client", lambda network, **kwargs: client)
    return fake


def _stderr_json(result) -> dict:
    """The ``{"error": ...}`` record a failed JSON-mode command prints to stderr."""
    text = result.stderr if hasattr(result, "stderr") and result.stderr else result.output
    return json.loads(text[text.index("{") :])


def test_cli_show_json_has_stable_fields(emission_cli):
    result = invoke("--json", "subnets", "emission", "show", "--netuid", "1")
    assert result.exit_code == 0, result.output
    record = json.loads(result.output)
    assert list(record) == SHOW_FIELDS
    assert record["weights"] == EMISSION_WEIGHTS_INFO["weights"]
    assert record["shares"]["validator"] == pytest.approx(0.41, abs=1e-4)
    assert record["root_share"] == pytest.approx(BASELINE)
    assert record["baseline_root_share"] == pytest.approx(BASELINE)
    assert record["validator_share_after_root"] == pytest.approx(0.41 - BASELINE, abs=1e-4)
    assert record["root_capped"] is False
    assert record["min_validator"] == MIN_VALIDATOR
    assert record["limits"]["validator"]["min_parts"] == MIN_VALIDATOR
    assert record["limits"]["validator"]["max"] == 0.5
    assert record["limits"]["owner"] == {
        "min": 0.0,
        "max": pytest.approx(0.33),
        "min_parts": 0,
        "max_parts": ew.MAX_OWNER,
        "why": "0 turns the owner cut off",
    }
    assert record["rate_limit"] == {
        "limit_blocks": 50_400,
        "last_change_block": 0,
        "next_allowed_block": 100,
        "blocks_until_allowed": 0,
        "owner_can_change_now": True,
    }


def test_cli_show_human_output(emission_cli):
    human = invoke("subnets", "emission", "show", "--netuid", "1")
    assert human.exit_code == 0, human.output
    out = human.output
    for needle in (
        "Vector",
        "burn  0.00%",
        "recycle  0.00%",
        "owner  18.00%",
        "validator  41.00%",
        "miner  41.00%",
        "Root",
        "root share of emission  1.7",
        "paid off the top of the validator slot",
        "root baseline share  1.7",
        "global TaoWeight (5.27%)",
        "recomputed every block",
        f"validators after root  {(DEFAULT_VALIDATOR_SHARE - BASELINE) * 100:.4f}%",
        f"validator floor  > {FLOOR_TEXT}",
        "root tao  5,443,000 TAO",
        "alpha issuance  6,457,000 alpha",
        "next owner change  now",
        "Allowed",
        f"validator  {MIN_VALIDATOR_TEXT} to 50.0000%",
        "miner  0.00% to 100.00%",
        "burn  0.00% to 100.00%",
        "recycle  0.00% to 100.00%",
        "sum  = 100%",
        "set-value --netuid 1",
    ):
        assert needle in out, (needle, out)


def test_cli_show_reports_a_capped_root_share_and_a_closed_window(emission_cli):
    # The baseline grew past a 5% validator slot after it was set: root takes
    # the whole slot and the owner must raise the share to pay validators again.
    low = ew.renormalize(EMISSION_WEIGHTS_INFO["weights"], {"validator": ew.parse_share("5%")})
    capped = dict(
        EMISSION_WEIGHTS_INFO,
        weights=low,
        owner=low[ew.OWNER],
        validator=low[ew.VALIDATOR],
        miner=low[ew.MINER],
        root_baseline_share=ew.parse_share("6%"),
        root_share=low[ew.VALIDATOR],
    )
    emission_cli.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", capped)
    emission_cli.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], 90)
    human = invoke("subnets", "emission", "show", "--netuid", "1")
    assert human.exit_code == 0, human.output
    assert "root share of emission  5.0000%  the baseline, capped at the validator slot" in (
        human.output
    )
    assert "root baseline share  6.0000%" in human.output
    assert "validators after root  0.0000%  nothing: raise the validator share" in human.output
    assert "validator floor  > 6.0000%" in human.output
    assert "validator  6.0000% to 50.0000%" in human.output
    assert "next owner change  block 50,490" in human.output
    assert "root is exempt" in human.output
    record = json.loads(invoke("--json", "subnets", "emission", "show", "--netuid", "1").output)
    assert record["root_capped"] is True
    assert record["root_share"] == pytest.approx(0.05)
    assert record["baseline_root_share"] == pytest.approx(0.06)
    assert record["validator_share_after_root"] == 0.0
    assert record["min_validator"] == ew.parse_share("6%") + 1
    assert record["rate_limit"]["next_allowed_block"] == 50_490
    assert record["rate_limit"]["owner_can_change_now"] is False


def test_cli_show_missing_subnet_exits_1(emission_cli):
    emission_cli.seed_runtime("SubnetInfoRuntimeApi", "get_subnet_emission_weights", None)
    result = invoke("--json", "subnets", "emission", "show", "--netuid", "7")
    assert result.exit_code == 1
    assert _stderr_json(result)["error"] == "subnet 7 does not exist or has no emission vector"


def test_cli_show_root_subnet_exits_1(emission_cli):
    result = invoke("--json", "subnets", "emission", "show", "--netuid", "0")
    assert result.exit_code == 1
    assert _stderr_json(result)["error"] == "subnet 0 does not exist or has no emission vector"


def test_cli_set_value_dry_run_renormalizes(emission_cli):
    result = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "owner",
        "--value",
        "10%",
    )
    assert result.exit_code == 0, result.output
    plan = json.loads(result.output)
    assert plan["ok"], plan
    assert plan["args"]["renormalize"] is True
    assert plan["args"]["slots"] == [2]
    preview = plan["preview"]
    assert preview["before"]["weights"] == EMISSION_WEIGHTS_INFO["weights"]
    assert preview["after"]["weights"][2] == ew.parse_share("10%")
    assert sum(preview["after"]["weights"]) == ONE
    assert preview["changed"] == ["owner", "validator", "miner"]
    assert preview["root"]["share_before"] == pytest.approx(BASELINE)
    assert preview["root"]["share_after"] == pytest.approx(BASELINE)
    validators_after = ew.share_to_float(preview["after"]["weights"][ew.VALIDATOR]) - BASELINE
    assert preview["root"]["validators_after"] == pytest.approx(validators_after)
    assert preview["root"]["global_tao_weight"] == pytest.approx(GLOBAL_TAO_WEIGHT)
    assert preview["rate_limit"]["owner_can_change_now"] is True
    assert "validator" in preview["limits"]
    assert "command" in plan
    assert emission_cli.submissions == []

    human = invoke(
        "--dry-run",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "owner",
        "--value",
        "10%",
    )
    assert human.exit_code == 0, human.output
    assert "dry run:" in human.output
    assert "owner 18.00% / validator 41.00% / miner 41.00% -> owner 10.00%" in human.output
    assert f"root keeps its baseline {BASELINE * 100:.4f}%" in human.output
    assert "alpha validators get" in human.output
    assert "run for real" in human.output


def test_cli_increase_and_decrease_dry_run(emission_cli):
    for verb in ("increase", "decrease"):
        result = invoke(
            "--json",
            "--dry-run",
            "subnets",
            "emission",
            verb,
            "--netuid",
            "1",
            "--slot",
            "validator",
            "--by",
            "5%",
        )
        assert result.exit_code == 0, (verb, result.output)
        plan = json.loads(result.output)
        assert plan["ok"], plan
        delta = ew.parse_share("5%") if verb == "increase" else -ew.parse_share("5%")
        assert plan["args"]["values"][0] == EMISSION_WEIGHTS_INFO["validator"] + delta
        assert plan["preview"]["after"]["weights"][ew.VALIDATOR] == plan["args"]["values"][0]


def test_cli_set_full_vector_dry_run(emission_cli):
    result = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set",
        "--netuid",
        "1",
        "--owner",
        "0.10",
        "--validator",
        "0.45",
        "--miner",
        "0.45",
    )
    assert result.exit_code == 0, result.output
    plan = json.loads(result.output)
    assert plan["ok"], plan
    assert plan["args"]["slots"] == [0, 1, 2, 3, 4]
    assert sum(plan["args"]["values"]) == ONE

    off = invoke(
        "--json",
        "subnets",
        "emission",
        "set",
        "--netuid",
        "1",
        "--owner",
        "10%",
        "--validator",
        "45%",
        "--miner",
        "40%",
    )
    assert off.exit_code == 2, off.output
    assert "must add up to 100%" in _stderr_json(off)["error"]


def test_cli_counts_the_gamma_shares_in_the_sum(emission_cli):
    _seed_gamma_share(emission_cli)
    record = json.loads(invoke("--json", "subnets", "emission", "show", "--netuid", "1").output)
    assert record["gamma_share"] == GAMMA_SHARE

    value = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "owner",
        "--value",
        "10%",
    )
    assert value.exit_code == 0, value.output
    assert sum(json.loads(value.output)["preview"]["after"]["weights"]) == ONE - GAMMA_SHARE

    full = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set",
        "--netuid",
        "1",
        "--owner",
        "18%",
        "--validator",
        "31%",
        "--miner",
        "41%",
    )
    assert full.exit_code == 0, full.output
    assert sum(json.loads(full.output)["args"]["values"]) == ONE - GAMMA_SHARE

    shares = ("--owner", "18%", "--validator", "31%", "--miner", "51%")
    over = invoke("subnets", "emission", "set", "--netuid", "1", *shares)
    assert over.exit_code == 2 and "--no-gamma removes them" in " ".join(over.output.split())
    ok = invoke("--dry-run", "subnets", "emission", "set", "--netuid", "1", *shares, "--no-gamma")
    assert ok.exit_code == 0, ok.output


def test_cli_shows_gamma_shares_and_targets(emission_cli):
    _seed_gamma_share(emission_cli)
    _seed_gamma_targets(emission_cli)
    record = json.loads(invoke("--json", "subnets", "emission", "show", "--netuid", "1").output)
    assert record["gamma_shares"] == {"2": GAMMA_SHARE}
    assert record["gamma_targets"] == {"2": True, "3": True, "4": False}
    human = invoke("subnets", "emission", "show", "--netuid", "1")
    assert human.exit_code == 0, human.output
    for needle in (
        "gamma:2  10.00%",
        "gamma  0.00% to 10.00%  per gamma share; at most 16 shares",
        "gamma targets  2, 3, 4 (gamma disabled)",
    ):
        assert needle in human.output, (needle, human.output)

    emission_cli.seed("SubtensorModule", "SubnetGammaEnabled", [2], False)
    emission_cli.seed("SubtensorModule", "SubnetUidToLeaseId", [1], 7)
    human = invoke("subnets", "emission", "show", "--netuid", "1").output
    assert "subnet 2 has gamma disabled, so every change must remove it (--gamma 2=0)" in human, (
        human
    )
    assert "gamma targets  none: this subnet is leased" in human, human
    emission_cli.seed("SubtensorModule", "SubnetGammaEmissionWhitelisted", [2], False)
    human = invoke("subnets", "emission", "show", "--netuid", "1").output
    assert (
        "subnet 2 is not whitelisted for gamma emission, so every change must remove it "
        "(--gamma 2=0)" in human
    ), human


def test_cli_sets_gamma_shares(emission_cli):
    _seed_gamma_share(emission_cli)
    _seed_gamma_targets(emission_cli)
    five = ew.parse_share("5%")

    def gamma_after(*args):
        result = invoke("--json", "--dry-run", "subnets", "emission", *args, "--netuid", "1")
        assert result.exit_code == 0, result.output
        preview = json.loads(result.output)["preview"]
        after = preview["gamma"]["after"]
        assert sum(preview["after"]["weights"]) + sum(after.values()) == ONE
        return after

    both = {"2": GAMMA_SHARE, "3": five}
    assert gamma_after("set-value", "--slot", "gamma:3", "--value", "5%") == both
    assert gamma_after("increase", "--slot", "gamma:3", "--by", "5%") == both
    shares = ("--owner", "18%", "--validator", "31%", "--miner", "36%")
    assert gamma_after("set", *shares, "--gamma", "3=5%") == both
    assert gamma_after("decrease", "--slot", "gamma:2", "--by", "10%") == {}
    shares = ("--owner", "18%", "--validator", "41%", "--miner", "41%")
    assert gamma_after("set", *shares, "--no-gamma") == {}
    for bad, needle in (
        (["3"], "invalid value for --gamma"),
        (["x=5%"], "invalid value for --gamma"),
        (["3=1%", "3=2%"], "names subnet 3 more than once"),
    ):
        flags = [arg for item in bad for arg in ("--gamma", item)]
        result = invoke("subnets", "emission", "set", *shares, *flags, "--netuid", "1")
        assert result.exit_code == 2 and needle in result.output
    for bad in ("gamma:x", "gamma"):
        result = invoke(
            "subnets", "emission", "set-value", "--slot", bad, "--value", "5%", "--netuid", "1"
        )
        assert result.exit_code == 2 and "invalid value for --slot" in result.output
    tx = ("tx", "set-subnet-emission-weights", "--netuid", "1", "--slots", "", "--values", "")
    for bad in ("3=5%", "3"):
        result = invoke(*tx, "--gamma", bad)
        assert result.exit_code == 2 and "expected a JSON object" in result.output

    real = invoke(
        "--yes",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "gamma:2",
        "--value",
        "0",
    )
    assert real.exit_code == 0, real.output
    assert "10.00% -> 0.00%" in real.output
    assert "their unconverted alpha goes to the miners" in real.output


def test_cli_rejects_gamma_shares_before_signing(emission_cli):
    result = invoke(
        "--json",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "gamma:9",
        "--value",
        "5%",
    )
    assert result.exit_code == 2, result.output
    error = _stderr_json(result)
    assert error["error"].startswith(
        "the chain would reject this change: GammaEmissionTargetNotWhitelisted"
    )
    assert error["note"].startswith(
        "allowed on subnet 1 right now: gamma 0.00% to 10.00% (per gamma share"
    )
    assert emission_cli.submissions == []


def test_cli_explains_rule_violations_before_submitting(emission_cli):
    result = invoke(
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "owner",
        "--value",
        "40%",
    )
    assert result.exit_code == 2, result.output
    assert "OwnerEmissionAboveMaximum" in result.output
    assert "may be at" in result.output and "33.00%" in result.output
    assert "allowed on subnet 1 right now: owner 0.00% to 33.00%" in result.output
    assert emission_cli.submissions == []

    too_low = invoke(
        "--json",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "validator",
        "--value",
        "1%",
    )
    assert too_low.exit_code == 2, too_low.output
    error = _stderr_json(too_low)
    assert error["error"].startswith(
        "the chain would reject this change: ValidatorEmissionTooLowToPreserveRoot"
    )
    assert f"must be above {FLOOR_TEXT} or validators would get nothing" in error["error"]
    assert error["note"].startswith(
        f"allowed on subnet 1 right now: validator {MIN_VALIDATOR_TEXT} to 50.0000%"
    )
    assert (
        error["help"]
        == "`btcli subnets emission show --netuid 1` prints the vector and every allowed range"
    )

    # Burn above the former 33% combined cap is allowed.
    high_burn = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "burn",
        "--value",
        "40%",
    )
    assert high_burn.exit_code == 0, high_burn.output
    high_burn_plan = json.loads(high_burn.output)
    assert high_burn_plan["ok"], high_burn_plan
    assert high_burn_plan["preview"]["after"]["weights"][ew.BURN] == ew.parse_share("40%")

    burn_ok = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "burn",
        "--value",
        "10%",
    )
    assert burn_ok.exit_code == 0, burn_ok.output
    burn_plan = json.loads(burn_ok.output)
    assert burn_plan["ok"], burn_plan
    assert burn_plan["preview"]["after"]["weights"][ew.BURN] == ew.parse_share("10%")

    bad_share = invoke(
        "subnets", "emission", "set-value", "--netuid", "1", "--slot", "owner", "--value", "lots"
    )
    assert (
        bad_share.exit_code == 2
        and "invalid value for --value: cannot read emission share" in bad_share.output
    )


def test_cli_decrease_rejects_more_than_the_slot_holds(emission_cli):
    result = invoke(
        "subnets", "emission", "decrease", "--netuid", "1", "--slot", "owner", "--by", "50%"
    )
    assert result.exit_code == 2, result.output
    assert "cannot take" in result.output


def test_cli_rate_limited_owner_is_blocked_with_exit_1(emission_cli):
    emission_cli.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], 90)
    result = invoke(
        "--json",
        "--dry-run",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "owner",
        "--value",
        "10%",
    )
    assert result.exit_code == 1, result.output
    plan = json.loads(result.output)
    assert plan["ok"] is False
    assert "next owner change at block 50,490" in plan["violations"][0]
    assert plan["preview"]["rate_limit"]["owner_can_change_now"] is False

    real = invoke(
        "--yes",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "owner",
        "--value",
        "10%",
    )
    assert real.exit_code == 1, real.output
    assert "root is exempt" in real.output
    assert emission_cli.submissions == []


def test_cli_set_value_submits_the_renormalized_vector(emission_cli):
    result = invoke(
        "--yes",
        "subnets",
        "emission",
        "set-value",
        "--netuid",
        "1",
        "--slot",
        "validator",
        "--value",
        "30%",
    )
    assert result.exit_code == 0, result.output
    (call, signer, _) = emission_cli.submissions[-1]
    assert (call.module, call.function) == ("AdminUtils", "sudo_set_subnet_emission_weights_v2")
    assert call.params["netuid"] == 1
    split = call.params["split"]
    assert [slot for slot, _ in split] == FIVE_SLOTS
    assert split[3] == ("Validator", ew.parse_share("30%"))
    assert sum(share for _, share in split) == ONE
    assert signer.startswith("5")
    # The review card names the move, root's unchanged cut and what validators keep.
    assert "41.00% -> 30.00%" in result.output
    assert "root share of emission" in result.output and "paid off the top" in result.output
    assert f"{BASELINE * 100:.4f}% -> {BASELINE * 100:.4f}%" in result.output
    assert "validators after root" in result.output
    assert f"-> {(0.30 - BASELINE) * 100:.4f}%" in result.output
    assert "next owner change after this" in result.output


# --- the owner rate limit is the chain's, not a constant of the SDK ----------

RATE_LIMIT_ITEM = ("SubtensorModule", "SubnetEmissionWeightsRateLimit")


def test_rate_limit_status_takes_the_chain_limit():
    assert ew.rate_limit_status(900, 1_000, 360) == {
        "limit_blocks": 360,
        "last_change_block": 900,
        "next_allowed_block": 1_260,
        "blocks_until_allowed": 260,
        "owner_can_change_now": False,
    }
    assert ew.rate_limit_status(900, 1_260, 360)["owner_can_change_now"]
    # A limit of zero disables the wait.
    assert ew.rate_limit_status(1_000, 1_000, 0)["owner_can_change_now"]


def test_intent_plan_follows_the_chain_rate_limit():
    client, fake = _client()
    fake.seed(*RATE_LIMIT_ITEM, [], 360)
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block - 10)
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert not plan.ok
    (block,) = plan.violations
    assert f"block {fake.block - 10 + 360:,}" in block and "root is exempt" in block
    assert plan.preview["rate_limit"]["limit_blocks"] == 360
    assert plan.preview["rate_limit"]["blocks_until_allowed"] == 350

    # One limit after the last change, the owner may change the vector again.
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block - 360)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert plan.ok, plan.violations

    # Root set the limit to zero: no wait, even right after a change.
    fake.seed(*RATE_LIMIT_ITEM, [], 0)
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert plan.ok, plan.violations


def test_read_reports_the_chain_rate_limit():
    client, fake = _client()
    fake.seed(*RATE_LIMIT_ITEM, [], 360)
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block - 10)
    info = asyncio.run(client.read("subnet_emission_weights", netuid=1))
    assert info.rate_limit_blocks == 360
    assert info.rate_limit()["next_allowed_block"] == fake.block - 10 + 360


def test_rate_limit_falls_back_on_a_runtime_without_the_storage_item():
    client, fake = _client()
    fake.missing_storage.add(RATE_LIMIT_ITEM)
    fake.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], fake.block - 10)
    info = asyncio.run(client.read("subnet_emission_weights", netuid=1))
    assert info.rate_limit_blocks == ew.OWNER_RATE_LIMIT_BLOCKS == 50_400
    intent = SetSubnetEmissionWeights(netuid=1, slots=["owner"], values=["10%"], renormalize=True)
    plan = asyncio.run(client.plan(intent, dev_wallet()))
    assert plan.preview["rate_limit"]["limit_blocks"] == 50_400


def test_cli_show_reports_the_chain_rate_limit(emission_cli):
    emission_cli.seed(*RATE_LIMIT_ITEM, [], 360)
    emission_cli.seed("SubtensorModule", "LastRateLimitedBlock", [RATE_LIMIT_KEY], 90)
    record = json.loads(invoke("--json", "subnets", "emission", "show", "--netuid", "1").output)
    assert record["rate_limit"]["limit_blocks"] == 360
    assert record["rate_limit"]["next_allowed_block"] == 450
    human = invoke("subnets", "emission", "show", "--netuid", "1")
    assert "next owner change  block 450" in human.output


def test_v1_and_gamma_targets_tolerate_pre_gamma_storage_absence():
    from bittensor.reads.subnets import emission_weights_info_v1, gamma_emission_targets

    _, fake = _client()
    fake.missing_storage.update(
        {
            ("SubtensorModule", "SubnetGammaEmission"),
            ("SubtensorModule", "SubnetGammaEmissionWhitelisted"),
            ("SubtensorModule", "SubnetGammaEnabled"),
        }
    )
    info = asyncio.run(
        emission_weights_info_v1(
            lambda method, params: fake.runtime_call(*method, params),
            lambda item, keys: fake.query(*item, keys),
            1,
        )
    )
    assert info is not None
    assert info["gamma_shares"] == []

    targets = asyncio.run(gamma_emission_targets(lambda item, keys: fake.query_map(*item, keys)))
    assert targets == {}
