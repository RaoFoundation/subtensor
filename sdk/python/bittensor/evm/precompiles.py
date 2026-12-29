"""The Bittensor EVM precompile catalog: addresses + ABIs as data.

Precompiles are the chain's native operations exposed as EVM contracts at
fixed addresses. The ABIs here are vendored from the subtensor repository
(``precompiles/src/solidity/*.abi``) and the addresses from each precompile's
``INDEX`` constant, so Hardhat/ethers/viem users can pull canonical artifacts
from this package instead of hunting through Rust sources — and the CLI can
encode calls without a web3 dependency.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from functools import cache
from pathlib import Path
from typing import Any

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_utils import function_abi_to_4byte_selector

from .addresses import pubkey_to_ss58, ss58_to_pubkey

_ABI_DIR = Path(__file__).parent / "abi"


@dataclass(frozen=True)
class Precompile:
    name: str  # CLI-facing name (kebab-case)
    index: int  # the runtime's INDEX constant
    abi_file: str
    description: str
    deprecated: bool = False

    @property
    def address(self) -> str:
        """The h160 the precompile lives at (INDEX as a low-u64-be address)."""
        return "0x" + self.index.to_bytes(20, "big").hex()

    @property
    def abi(self) -> list[dict]:
        return _load_abi(self.abi_file)

    def functions(self) -> list[dict]:
        return [entry for entry in self.abi if entry.get("type") == "function"]

    def function(self, name: str) -> dict:
        for entry in self.functions():
            if entry["name"] == name:
                return entry
        available = ", ".join(sorted(entry["name"] for entry in self.functions()))
        raise ValueError(f"{self.name} has no function {name!r}. Available: {available}")


@cache
def _load_abi(filename: str) -> list[dict]:
    return json.loads((_ABI_DIR / filename).read_text())


# Addresses are each precompile's INDEX in subtensor's precompiles/src/*.rs.
PRECOMPILES: dict[str, Precompile] = {
    p.name: p
    for p in (
        Precompile(
            "balance-transfer",
            2048,
            "balanceTransfer.json",
            "Transfer TAO from an EVM account to an ss58 account.",
        ),
        Precompile(
            "staking",
            2049,
            "staking.json",
            "Staking V1 — deprecated; amounts ride msg.value. Use staking-v2.",
            deprecated=True,
        ),
        Precompile(
            "metagraph",
            2050,
            "metagraph.json",
            "Read-only neuron/subnet state: stake, ranks, trust, axons, keys by (netuid, uid).",
        ),
        Precompile(
            "subnet",
            2051,
            "subnet.json",
            "Subnet registration and owner hyperparameter get/set pairs.",
        ),
        Precompile(
            "neuron",
            2052,
            "neuron.json",
            "Neuron lifecycle: burned registration, weights (direct and commit-reveal), serving.",
        ),
        Precompile(
            "staking-v2",
            2053,
            "stakingV2.json",
            "Staking V2: add/remove/move/transfer stake with explicit rao amounts.",
        ),
        Precompile(
            "uid-lookup",
            2054,
            "uidLookup.json",
            "Look up the uid(s) associated with an EVM address on a subnet.",
        ),
        Precompile(
            "alpha",
            2056,
            "alpha.json",
            "Subnet Alpha pools, prices, issuance, emissions, and owner configuration.",
        ),
        Precompile(
            "crowdloan",
            2057,
            "crowdloan.json",
            "Crowdloan operations from EVM.",
        ),
        Precompile(
            "leasing",
            2058,
            "leasing.json",
            "Subnet leasing operations from EVM.",
        ),
        Precompile(
            "proxy",
            2059,
            "proxy.json",
            "Manage proxy delegations and delayed proxy announcements from EVM.",
        ),
        Precompile(
            "address-mapping",
            2060,
            "addressMapping.json",
            "The chain's own h160 -> ss58-mirror mapping (addressMapping(address) -> bytes32).",
        ),
        Precompile(
            "voting-power",
            2061,
            "votingPower.json",
            "Validator voting power (stake EMA) per subnet: per-hotkey, totals, tracking state.",
        ),
        Precompile(
            "balance",
            2062,
            "balance.json",
            "Read free TAO balances and dispatch signed Balances operations.",
        ),
        Precompile(
            "scheduler",
            2063,
            "scheduler.json",
            "Read stable metadata for scheduled runtime calls.",
        ),
        Precompile(
            "drand",
            2064,
            "drand.json",
            "Read stored Drand beacon configuration and pulse data.",
        ),
        Precompile(
            "timestamp",
            2065,
            "timestamp.json",
            "Read the runtime timestamp and its per-block update state.",
        ),
        Precompile(
            "runtime-configuration",
            2066,
            "runtimeConfiguration.json",
            "Read stable global runtime configuration.",
        ),
        Precompile(
            "precompile-registry",
            2067,
            "registry.json",
            "Inspect precompile lifecycle and operational availability.",
        ),
        Precompile(
            "gamma",
            2068,
            "gamma.json",
            "Mint, hold, move, send and spend gamma and set services; read deposits, balances, "
            "spends and services.",
        ),
        Precompile(
            "ed25519-verify",
            1026,
            "ed25519Verify.json",
            "Verify an ed25519 signature on-chain (prove ss58 key ownership from EVM).",
        ),
        Precompile(
            "sr25519-verify",
            1027,
            "sr25519Verify.json",
            "Verify an sr25519 signature on-chain.",
        ),
    )
}

# Functions that still exist in the ABI but are stubbed or superseded on
# chain. The CLI marks these in listings and warns before calling them.
DEPRECATED_FUNCTIONS: dict[str, dict[str, str]] = {
    "metagraph": {
        "getRank": "always returns 0 on chain; derive standing from getIncentive",
        "getTrust": "always returns 0 on chain; trust is no longer computed",
    },
    "staking-v2": {
        "getColdkeySwapStatus": "always returns empty status on chain; coldkey swaps are immediate",
        "getColdkeySwapDelays": "always returns (0, 0) on chain; coldkey swaps are immediate",
    },
    "neuron": {
        "announceColdkeySwap": "always reverts on chain; use swapColdkey",
        "announceColdkeySwapV2": "always reverts on chain; use swapColdkey",
        "executeAnnouncedColdkeySwap": "always reverts on chain; use swapColdkey",
        "disputeColdkeySwap": "always reverts on chain; use swapColdkey",
        "clearColdkeySwapAnnouncement": "always reverts on chain; use swapColdkey",
    },
}

# For state-changing functions: the substrate role the caller's ss58 mirror
# plays when the precompile dispatches the underlying chain call. This is the
# single most surprising semantic of the precompile layer, so the CLI states
# it in every transaction preview.
CALLER_ROLES: dict[str, dict[str, str]] = {
    "balance-transfer": {"transfer": "sending account (must hold the funds)"},
    "staking-v2": {
        "addStake": "coldkey (owns the resulting stake)",
        "addStakeLimit": "coldkey (owns the resulting stake)",
        "removeStake": "coldkey (must own the stake)",
        "removeStakeLimit": "coldkey (must own the stake)",
        "removeStakeFull": "coldkey (must own the stake)",
        "removeStakeFullLimit": "coldkey (must own the stake)",
        "moveStake": "coldkey (must own the stake)",
        "moveStakeLimit": "coldkey (must own the stake)",
        "transferStake": "coldkey (must own the stake)",
        "burnAlpha": "coldkey (must own the stake)",
        "addProxy": "delegating coldkey",
        "removeProxy": "delegating coldkey",
        "approve": "approving coldkey",
        "increaseAllowance": "approving coldkey",
        "decreaseAllowance": "approving coldkey",
        "transferStakeFrom": "approved spender",
    },
    "neuron": {
        "burnedRegister": "coldkey (pays the burn, owns the neuron)",
        "setWeights": "hotkey (must be the registered hotkey)",
        "commitWeights": "hotkey (must be the registered hotkey)",
        "revealWeights": "hotkey (must be the registered hotkey)",
        "serveAxon": "hotkey (must be the registered hotkey)",
        "serveAxonTls": "hotkey (must be the registered hotkey)",
        "servePrometheus": "hotkey (must be the registered hotkey)",
        "swapColdkey": "coldkey (moves everything it owns to the new coldkey)",
    },
    "subnet": {
        "registerNetwork": "subnet owner coldkey (becomes the owner)",
    },
    "proxy": {
        "addProxy": "delegating account",
        "removeProxy": "delegating account",
    },
    "gamma": {
        "mintGamma": "coldkey (pays the TAO, owns the gamma)",
        "mintGammaWithStake": "coldkey (must own the stake, owns the gamma)",
        "moveGamma": "coldkey (must own the deposit)",
        "closeGammaDeposit": "coldkey (must own the deposit)",
        "setGammaDepositDailySpendCap": "coldkey (must own the deposit)",
        "depositGamma": "coldkey (must hold the balance)",
        "withdrawGamma": "coldkey (must own the deposit)",
        "transferGamma": "sending coldkey (must hold the gamma)",
        "spendGamma": "hotkey (spends the deposit at its own address)",
        "setService": "coldkey (must own the hotkey)",
    },
}

# ABI parameter names whose uint values are rao (1 TAO = 1e9), not the EVM's
# 18-decimal wei — used to render amounts as TAO in previews.
_RAO_PARAM_NAMES = frozenset(
    {
        "amount",
        "limit_price",
        "limitPrice",
        "absoluteAmount",
        "increaseAmount",
        "decreaseAmount",
        "tao",
        "alpha",
        "amountRao",
        "alphaAmount",
    }
)


# Gamma-denominated parameters (10^9 units per gamma, one gamma per US dollar), by
# function; they take precedence over the rao names above.
_GAMMA_PARAMS: dict[str, frozenset[str]] = {
    "mintGamma": frozenset({"minAmountOut", "dailySpendCap"}),
    "mintGammaWithStake": frozenset({"minAmountOut", "dailySpendCap"}),
    "moveGamma": frozenset({"amount"}),
    "setGammaDepositDailySpendCap": frozenset({"dailySpendCap"}),
    "spendGamma": frozenset({"amount"}),
    "depositGamma": frozenset({"amount", "dailySpendCap"}),
    "withdrawGamma": frozenset({"amount"}),
    "transferGamma": frozenset({"amount"}),
}


def function_deprecation(precompile_name: str, function_name: str) -> "str | None":
    """The deprecation note for a precompile function, if any."""
    return DEPRECATED_FUNCTIONS.get(precompile_name, {}).get(function_name)


def caller_role(precompile_name: str, function_name: str) -> "str | None":
    """The substrate role the caller's ss58 mirror plays in this call, if known."""
    return CALLER_ROLES.get(precompile_name, {}).get(function_name)


def describe_arguments(fn_abi: dict, args: "list[Any]") -> dict[str, str]:
    """Human-readable echo of coerced call arguments for a preview.

    ``bytes32`` key parameters are shown with their ss58 form; uint parameters
    known to be rao-denominated are shown in TAO, and gamma-denominated ones in
    gamma — the places where a wrong-but-plausible value would otherwise sail
    through to a revert.
    """
    gamma_params = _GAMMA_PARAMS.get(fn_abi["name"], frozenset())
    described: dict[str, str] = {}
    for param, raw in zip(fn_abi["inputs"], args):
        name, abi_type = param["name"], _canonical_type(param)
        value = coerce_argument(abi_type, raw)
        if abi_type == "bytes32" and isinstance(value, bytes) and len(value) == 32:
            try:
                described[name] = f"0x{value.hex()} (ss58 {pubkey_to_ss58('0x' + value.hex())})"
                continue
            except Exception:
                pass
        if abi_type.startswith("uint") and name in gamma_params:
            described[name] = f"{int(value):,} (= {_nine_decimals(value)} gamma)"
            continue
        if abi_type.startswith("uint") and name in _RAO_PARAM_NAMES:
            described[name] = f"{int(value):,} rao (= {int(value) / 10**9:,.9f} TAO/alpha)"
            continue
        described[name] = str(raw)
    return described


def _nine_decimals(units: int) -> str:
    """Exact display of an amount in 10^9 units per whole token."""
    n = int(units)
    sign = "-" if n < 0 else ""
    whole, frac = divmod(abs(n), 10**9)
    return f"{sign}{whole:,}.{frac:09d}"


# Standard Ethereum precompiles also live on the Bittensor EVM (no ABI needed
# here; listed for discovery/doctor output).
STANDARD_PRECOMPILES: dict[str, int] = {
    "ecrecover": 1,
    "sha256": 2,
    "ripemd160": 3,
    "identity": 4,
    "modexp": 5,
    "dispatch": 6,
    "bn128-mul": 7,
    "bn128-pairing": 8,
    "bn128-add": 9,
    "sha3-fips256": 1024,
    "ecrecover-publickey": 1025,
}


def get_precompile(name: str) -> Precompile:
    try:
        return PRECOMPILES[name]
    except KeyError:
        raise ValueError(
            f"unknown precompile {name!r}. Available: {', '.join(sorted(PRECOMPILES))}"
        ) from None


def coerce_argument(abi_type: str, raw: Any) -> Any:
    """Parse one CLI-shaped argument into what the ABI type expects.

    ``bytes32`` accepts an ss58 address (converted to its public key) or
    0x-hex — precompile interfaces take hotkeys/coldkeys as ``bytes32``, and
    nobody should have to run the conversion by hand.
    """
    text = str(raw).strip()
    if abi_type.endswith("[]"):
        inner = abi_type[:-2]
        parts = (
            raw
            if isinstance(raw, list)
            else json.loads(text)
            if text.startswith("[")
            else text.split(",")
        )
        return [coerce_argument(inner, part) for part in parts]
    if abi_type.startswith(("uint", "int")):
        val = int(text, 16 if text.startswith(("0x", "0X", "-0x", "-0X")) else 10)
        if abi_type.startswith("uint"):
            bits = int(abi_type[4:] or "256")
            if val < 0 or val >= (1 << bits):
                raise ValueError(
                    f"{abi_type} expects an integer in [0, {(1 << bits) - 1}], got {raw!r}"
                )
        else:
            bits = int(abi_type[3:] or "256")
            lo, hi = -(1 << (bits - 1)), (1 << (bits - 1)) - 1
            if val < lo or val > hi:
                raise ValueError(f"{abi_type} expects an integer in [{lo}, {hi}], got {raw!r}")
        return val
    if abi_type == "bool":
        low = text.lower()
        if low in ("1", "true", "yes", "y"):
            return True
        if low in ("0", "false", "no", "n"):
            return False
        raise ValueError(f"bool expects a boolean (true/false), got {raw!r}")
    if abi_type == "address":
        return text
    if abi_type.startswith("bytes"):
        if not text.startswith(("0x", "0X")):
            if abi_type == "bytes32":
                # ss58 -> 32-byte public key, the shape hotkey/coldkey params take
                return bytes.fromhex(ss58_to_pubkey(text)[2:])
            raise ValueError(f"{abi_type} expects 0x-hex, got {raw!r}")
        try:
            raw_bytes = bytes.fromhex(text[2:])
        except ValueError:
            raise ValueError(f"{abi_type} expects 0x-hex, got {raw!r}") from None
        suffix = abi_type[5:]
        if suffix.isdigit() and len(raw_bytes) != int(suffix):
            raise ValueError(
                f"{abi_type} expects exactly {int(suffix)} bytes, "
                f"got {len(raw_bytes)} bytes ({raw!r})"
            )
        return raw_bytes
    return text


def encode_call(fn_abi: dict, args: "list[Any]") -> str:
    """ABI-encode a function call (selector + arguments) as 0x-hex calldata."""
    types = [_canonical_type(i) for i in fn_abi["inputs"]]
    if len(args) != len(types):
        names = ", ".join(f"{i['type']} {i['name']}" for i in fn_abi["inputs"])
        raise ValueError(f"{fn_abi['name']} expects {len(types)} argument(s): ({names})")
    coerced = [coerce_argument(t, a) for t, a in zip(types, args)]
    selector = function_abi_to_4byte_selector(fn_abi)
    return "0x" + (selector + abi_encode(types, coerced)).hex()


def decode_result(fn_abi: dict, data: "str | bytes") -> "list[Any]":
    """Decode an eth_call result according to the function's output types."""
    raw = bytes.fromhex(data.removeprefix("0x")) if isinstance(data, str) else bytes(data)
    types = [_canonical_type(o) for o in fn_abi.get("outputs", [])]
    if not types or not raw:
        return []
    return [_jsonable(value) for value in abi_decode(types, raw)]


def _canonical_type(param: dict) -> str:
    """The ABI type string for encoding, expanding tuple components."""
    abi_type = param["type"]
    if abi_type.startswith("tuple"):
        inner = ",".join(_canonical_type(c) for c in param["components"])
        return f"({inner})" + abi_type[len("tuple") :]
    return abi_type


def _jsonable(value: Any) -> Any:
    if isinstance(value, bytes):
        return "0x" + value.hex()
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    return value
