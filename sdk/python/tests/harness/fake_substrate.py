"""An in-memory :class:`bittensor.Substrate` implementation.

The SDK's chain-access seam is the ``Substrate`` protocol
(``bittensor/_substrate.py``): the executor, intents, reads, and namespaces
are all written against it, never against a websocket. ``FakeSubstrate``
implements the whole protocol over plain dicts, so ``Client``, plan/execute,
policy enforcement, and every registered read can be exercised with no
network and no chain.

Storage model:

- ``seed(module, item, params, value)`` pins one storage entry;
- ``seed_default(module, item, value)`` answers any key of that item;
- unseeded items fall back to ``DEFAULT_STORAGE`` (permissive values chosen so
  intent pre-flight checks pass: the hotkey is registered, no rate limits,
  commit-reveal off), then to ``None`` — exactly what a miss decodes to.
- unseeded entries in ``missing_storage`` model absent runtime metadata.

Writes are recorded, never applied: ``submit`` appends to ``submissions`` and
returns the next queued :class:`ExtrinsicResult` (default: success). Chain
state does not change on submit; tests assert on the composed call instead.
"""

from __future__ import annotations

from collections import defaultdict
from hashlib import blake2b
from typing import Any, AsyncIterator, Optional

from bittensor._transport import codec as codec_mod
from bittensor._transport.contract import HashedSigningSnapshot, MultisigAccount
from bittensor._transport.errors import RuntimeApiNotFound, StorageFunctionNotFound
from bittensor.balance import Balance
from bittensor.result import ExtrinsicResult
from bittensor.settings import DEFAULT_ERA_PERIOD

# Value returned for storage items not seeded by the test. Keyed by
# (module, item); chosen so intent build/warnings pre-flight checks pass.
DEFAULT_STORAGE: dict[tuple[str, str], Any] = {
    ("SubtensorModule", "Uids"): 0,  # the hotkey is registered (uid 0)
    ("SubtensorModule", "CommitRevealWeightsEnabled"): False,
    ("SubtensorModule", "WeightsSetRateLimit"): 0,  # no rate limit
    ("SubtensorModule", "LastUpdate"): 0,
    ("SubtensorModule", "MinAllowedWeights"): 0,
    ("SubtensorModule", "MaxWeightsLimit"): 65535,
    ("SubtensorModule", "Tempo"): 360,
    ("SubtensorModule", "RevealPeriodEpochs"): 1,
    ("SubtensorModule", "Delegates"): 0,
    ("SubtensorModule", "TxRateLimit"): 1000,
    ("SubtensorModule", "NetworksAdded"): True,
    ("SubtensorModule", "BlocksSinceLastStep"): 0,
    ("SubtensorModule", "Burn"): 10**9,
    ("SubtensorModule", "TotalAlphaStaked"): 0,
    ("SubtensorModule", "Difficulty"): 10**7,
    ("SubtensorModule", "ImmunityPeriod"): 4096,
    ("SubtensorModule", "SubnetworkN"): 0,
    ("SubtensorModule", "NetworkRegisteredAt"): 0,
    ("SubtensorModule", "SubnetLocked"): 10**9,
    ("SubtensorModule", "SubnetEmissionEnabled"): True,
    ("SubtensorModule", "SubnetGammaEmissionWhitelisted"): False,
    ("SubtensorModule", "GammaSpent"): 0,
    ("SubtensorModule", "GammaSpentByPayer"): 0,
    # The canonical pool: 1,000 TAO and 400,000 tUSD, enabled, with the default terms.
    ("Tusd", "Balances"): 1_000 * 10**9,
    ("Tusd", "BridgeOutstanding"): 500_000 * 10**9,
    # A bridge to Base.
    ("Tusd", "Bridges"): {
        "route": {
            "origin": {"Evm": 8453},
            "domain": 8453,
            "portal": "0x" + "00" * 12 + "b0" * 20,
            "asset": "Usdc",
        },
        "mint_cap": 1_000_000 * 10**9,
        "enabled": True,
    },
    ("LiquidityBook", "Enabled"): True,
    ("LiquidityBook", "ReserveTao"): 1_000 * 10**9,
    ("LiquidityBook", "ReserveTusd"): 400_000 * 10**9,
    ("LiquidityBook", "ActiveId"): 8_391_465,
    ("LiquidityBook", "Bins"): {"tao": 10 * 10**9, "tusd": 4_000 * 10**9, "shares": 10**12},
    ("LiquidityBook", "Fees"): {
        "base_factor": 15_000,
        "variable_fee_control": 0,
        "filter_period": 30,
        "decay_period": 600,
        "reduction_factor": 5_000,
        "max_volatility": 0,
    },
    ("LiquidityBook", "Caps"): {"per_swap": 20_000, "per_window": 200_000, "window": 300},
    ("Rails", "NextOrder"): 1,
    ("Rails", "TaoSupply"): 0,
    ("Rails", "TaoCap"): 0,
    ("Rails", "AlphaSupply"): 0,
    ("Rails", "BasketSupply"): 0,
    ("System", "Account"): {"data": {"free": 0, "reserved": 0, "frozen": 0}},
    ("TransactionFeeParameters", "ColdkeySwapCost"): 100_000_000,
    ("Timestamp", "Now"): 1_700_000_000_000,
}

DEFAULT_CONSTANTS: dict[tuple[str, str], Any] = {
    ("Aura", "SlotDuration"): 12_000,
    ("Balances", "ExistentialDeposit"): 500,
    ("Multisig", "DepositBase"): 132_000_000,
    ("Multisig", "DepositFactor"): 32_000_000,
    ("SubtensorModule", "InitialStartCallDelay"): 100,
    ("LiquidityBook", "BinStep"): 20,
}

# Runtime-API results answered when the test seeds nothing. Chosen so intent
# builds that consult chain state (e.g. the alpha price backing the default
# slippage-protection limit) work offline.
DEFAULT_RUNTIME: dict[tuple[str, str], Any] = {
    ("SwapRuntimeApi", "current_alpha_price"): 10**9,  # 1 TAO per alpha
    ("SubnetRegistrationRuntimeApi", "get_network_registration_cost"): 10**9,
    ("BetaBasketRuntimeApi", "get_validator_basket"): [],
    # 1 TAO buys 1 alpha worth 1 TAO, minting 400 gamma.
    ("GammaRuntimeApi", "sim_mint_gamma"): {"Ok": (10**9, 10**9, 400 * 10**9)},
    ("GammaRuntimeApi", "sim_mint_gamma_with_stake"): {"Ok": (10**9, 10**9, 400 * 10**9)},
    # The canonical pool at 400 dollars a TAO, and a hub that settles at the same price.
    ("LiquidityBookApi", "quote_tusd_for_tao"): 10**9,
    ("LiquidityBookApi", "quote_tao_for_tusd"): 400 * 10**9,
    ("LiquidityBookApi", "spot_price"): 400 * 10**9,
    ("LiquidityBookApi", "twap_price"): 400 * 10**9,
    ("RailsApi", "baskets"): [],
    ("RailsApi", "markets"): [],
    ("RailsApi", "quote_order"): {"Ok": 10**9},
    ("RailsApi", "quote_bridge_out"): {"Ok": 100 * 10**9},
    ("RailsApi", "alpha_rate"): 10**18,
    # The limits that a chain starts with, at their third version, half used.
    ("RailsApi", "bridge_limits"): (
        {
            "escrow_cap": 50_000 * 10**9,
            "per_message": 2_000 * 10**9,
            "chain_hourly": 5_000 * 10**9,
            "netuid_hourly": 2_000 * 10**9,
            "min_deposit": 5 * 10**9,
            "basket_hourly": 2_000 * 10**9,
            "basket_cap": 25_000 * 10**9,
        },
        3,
    ),
    ("RailsApi", "bridge_limit_available"): 1_000 * 10**9,
    ("RailsApi", "chain_escrow"): 25_000 * 10**9,
    # A validator basket whose shares are worth 1.05 TAO each.
    ("RailsApi", "basket_rate"): 105 * 10**16,
    ("RailsApi", "basket_stakes"): [],
    ("RailsApi", "basket_idle"): 0,
    ("RailsApi", "basket_limit_available"): 1_500 * 10**9,
    # 1 alpha staked, for the mint_gamma_with_stake sample.
    # Enough root stake for open_short_with_root_stake against the default
    # quote_open_short cover (≈3.25 TAO at 5% tolerance).
    ("StakeInfoRuntimeApi", "get_stake_info_for_hotkey_coldkey_netuid"): {"stake": 10 * 10**9},
    # Lending at its launch parameters, on a pool of 1,000 TAO and 1,000 alpha.
    ("LendingRuntimeApi", "params"): {
        "is_shorting_enabled": True,
        "short": {
            "cover_bps": 40_000,
            "max_short_share_bps": 100,
            "max_short_duration_blocks": 50_400,
        },
        "lending": {
            "min_notional": 10**9,
            "apr_bps": 1_800,
            "yield_margin_bps": 500,
            "rate_cap_bps": 20_000,
            "charge_interval_blocks": 1_800,
        },
    },
    ("LendingRuntimeApi", "long_params"): {
        "is_longing_enabled": True,
        "is_buy_longing_enabled": True,
        "long": {
            "dump_cover_bps": 10_000,
            "max_long_share_bps": 100,
            "max_long_duration_blocks": 50_400,
            "apr_bps": 1_800,
            "rate_cap_bps": 20_000,
        },
    },
    # v1 MarketViewV1 shape (no long_staker_yield_bps) for older-runtime fallback.
    ("LendingRuntimeApi", "market"): {
        "pool_tao": 1_000 * 10**9,
        "pool_alpha": 1_000 * 10**9,
        "spot_price": {"bits": 2**64},
        "synthetic_outstanding": 0,
        "residual_alpha": 0,
        "short_proceeds_total": 0,
        "cap_room": 9 * 10**9,
        "staker_yield_bps": 0,
        "base_rate_bps": 1_800,
        "long_lift_total": 0,
        "long_cap_room": 9 * 10**9,
        "long_base_rate_bps": 1_800,
        "in_emission_set": True,
        "is_dissolving": False,
    },
    # v2 MarketView: adds long_staker_yield_bps (LendingRuntimeApi::market_v2).
    ("LendingRuntimeApi", "market_v2"): {
        "pool_tao": 1_000 * 10**9,
        "pool_alpha": 1_000 * 10**9,
        "spot_price": {"bits": 2**64},
        "synthetic_outstanding": 0,
        "residual_alpha": 0,
        "short_proceeds_total": 0,
        "cap_room": 9 * 10**9,
        "staker_yield_bps": 0,
        "base_rate_bps": 1_800,
        "long_lift_total": 0,
        "long_cap_room": 9 * 10**9,
        "long_staker_yield_bps": 0,
        "long_base_rate_bps": 1_800,
        "in_emission_set": True,
        "is_dissolving": False,
    },
    # A short of 1 alpha sells for 1 TAO and needs 3 TAO of collateral; its close
    # buys the alpha back for 1 TAO.
    ("LendingRuntimeApi", "quote_open_short"): {
        "Ok": {
            "proceeds": 10**9,
            "notional": 10**9,
            "cover": 4 * 10**9,
            "min_collateral": 3 * 10**9,
        }
    },
    ("LendingRuntimeApi", "quote_close_short"): {
        "Ok": {"interest": 0, "cost": 10**9, "refund": 3 * 10**9}
    },
    # A long of 1 TAO takes 1 alpha out of the pool and needs 0.5 alpha of
    # collateral; its close repays the 1 TAO.
    ("LendingRuntimeApi", "quote_open_long"): {
        "Ok": {"lifted_alpha": 10**9, "required_alpha": 15 * 10**8}
    },
    ("LendingRuntimeApi", "quote_close_long"): {
        "Ok": {
            "interest_burned": 0,
            "alpha_sold": 0,
            "lifted_tao": 10**9,
            "lifted_alpha": 10**9,
            "collateral_returned": 10**9,
        }
    },
    # A buying long of 1 TAO takes 1 alpha out of the pool, needs 0.5 alpha of
    # collateral and buys 0.9 alpha; its close sells 1.1 alpha for the 1 TAO.
    ("LendingRuntimeApi", "quote_open_buy_long"): {
        "Ok": {"lifted_alpha": 10**9, "required_alpha": 15 * 10**8, "alpha_bought": 9 * 10**8}
    },
    ("LendingRuntimeApi", "quote_close_buy_long"): {
        "Ok": {
            "interest_burned": 0,
            "interest_alpha_sold": 0,
            "lifted_tao": 10**9,
            "alpha_sold": 11 * 10**8,
            "lifted_alpha": 10**9,
            "collateral_returned": 3 * 10**8,
        }
    },
}

GENESIS_HASH = "0x" + "00" * 32


def _freeze(value: Any) -> Any:
    """Hashable stand-in for a storage key part; enum keys arrive as dicts."""
    if isinstance(value, dict):
        return tuple((k, _freeze(v)) for k, v in value.items())
    if isinstance(value, list):
        return tuple(_freeze(v) for v in value)
    return value


def _key(params: Optional[list]) -> tuple:
    return tuple(_freeze(p) for p in (params or []))


class ComposedCall:
    """What ``FakeSubstrate.compose`` returns: the generated ``Call``'s fields
    plus the attributes intents read off a production composed call (a
    scalecodec ``GenericCall``): ``call_hash`` and ``data``. Unpacks like
    the 3-tuple so structural assertions stay simple."""

    def __init__(self, module: str, function: str, params: dict):
        self.module = module
        self.function = function
        self.params = params

    def __iter__(self):
        return iter((self.module, self.function, self.params))

    @property
    def call_hash(self) -> bytes:
        return blake2b(
            repr((self.module, self.function, self.params)).encode(), digest_size=32
        ).digest()

    @property
    def data(self) -> bytes:
        # Stand-in for the SCALE-encoded call bytes; deterministic in the call.
        return repr((self.module, self.function, self.params)).encode()

    def __repr__(self) -> str:
        return f"ComposedCall({self.module}.{self.function}, {self.params})"

    def __eq__(self, other) -> bool:
        return isinstance(other, ComposedCall) and tuple(self) == tuple(other)


def success_result(block: int = 100) -> ExtrinsicResult:
    return ExtrinsicResult(
        success=True,
        message="Success",
        block_hash=f"0x{block:064x}",
        extrinsic_id=f"{block}-0001",
        fee=Balance.from_rao(124_414),
        events=[],
    )


class FakeSubstrate:
    """See module docstring. Satisfies the ``bittensor.Substrate`` protocol."""

    def __init__(self) -> None:
        self.token_symbols: dict[int, str] = {}
        self.connected = False
        self.closed = False
        self.block = 100
        self.chain_kind = "Local"
        self.finalized = 100
        self.runtime_spec_version = 300

        # (module, item) -> {params-tuple: value}
        self._storage: dict[tuple[str, str], dict[tuple, Any]] = defaultdict(dict)
        # (module, item) -> value answering any key
        self._storage_defaults: dict[tuple[str, str], Any] = {}
        # Default fixtures model the legacy deposit constants; seeding this
        # storage item opts into the configurable runtime's metadata.
        # The owner lock aggregates exist only in older runtimes' metadata;
        # seeding one opts into that layout.
        self.missing_storage = {
            ("HashedAccounts", "HashedAccountRegistrationDeposit"),
            ("SubtensorModule", "OwnerLock"),
            ("SubtensorModule", "DecayingOwnerLock"),
        }
        # (module, item) -> [(key, value)] for query_map
        self._maps: dict[tuple[str, str], list[tuple[Any, Any]]] = {
            # Every account holds a tenth of the bin just above the pool's price.
            ("LiquidityBook", "Positions"): [(8_391_466, 10**11)],
        }
        self._constants: dict[tuple[str, str], Any] = dict(DEFAULT_CONSTANTS)
        # (api, method) -> value, or callable(params) -> value
        self._runtime: dict[tuple[str, str], Any] = dict(DEFAULT_RUNTIME)
        # Default fixtures model a runtime from before this method; seeding
        # it opts into a runtime that has it.
        self.missing_runtime = {("SubnetInfoRuntimeApi", "get_subnet_emission_weights_v2")}

        self.fee = Balance.from_rao(124_414)
        self.weight = {"ref_time": 1_000_000, "proof_size": 3_593}
        self.mev_key: Optional[bytes] = None
        self._nonces: dict[str, int] = defaultdict(int)

        # Every submitted (composed_call, signer_ss58, options) in order.
        self.submissions: list[tuple[Any, str, dict]] = []
        # Results handed out by submit/submit_signed/submit_multisig, FIFO;
        # empty -> a fresh success result.
        self.pending_results: list[ExtrinsicResult] = []
        # Receipts handed out by find_extrinsic (the decrypted inner extrinsic
        # of a shielded submission), FIFO; empty -> a fresh success result.
        self.inner_results: list[ExtrinsicResult] = []
        # block number -> decoded System.Events records, for event-driven waits.
        self._events: dict[int, list[dict]] = {}

    # -- seeding -------------------------------------------------------------

    def seed(self, module: str, item: str, params: Optional[list], value: Any) -> None:
        self._storage[(module, item)][_key(params)] = value

    def seed_default(self, module: str, item: str, value: Any) -> None:
        self._storage_defaults[(module, item)] = value

    def seed_map(self, module: str, item: str, pairs: list[tuple[Any, Any]]) -> None:
        self._maps[(module, item)] = pairs

    def seed_constant(self, module: str, name: str, value: Any) -> None:
        self._constants[(module, name)] = value

    def seed_runtime(self, api: str, method: str, value: Any) -> None:
        """``value`` may be a plain result or a callable of the params list."""
        self._runtime[(api, method)] = value

    def queue_result(self, result: ExtrinsicResult) -> None:
        self.pending_results.append(result)

    def seed_events(self, block: int, events: list[dict]) -> None:
        self._events[int(block)] = list(events)

    @property
    def last_call(self) -> Any:
        return self.submissions[-1][0]

    # -- display metadata ------------------------------------------------------

    def balance(self, rao: int, netuid: int = 0) -> Balance:
        symbol = self.token_symbols.get(netuid) if netuid else None
        return Balance(int(rao), netuid, symbol)

    # -- lifecycle -------------------------------------------------------------

    async def connect(self) -> None:
        self.connected = True

    async def close(self) -> None:
        self.closed = True

    # -- reads -----------------------------------------------------------------

    async def block_hash(self, block: Optional[int] = None) -> str:
        return f"0x{(self.block if block is None else block):064x}"

    async def chain_type(self) -> str:
        return self.chain_kind

    async def block_number(self) -> int:
        return self.block

    async def finalized_block_number(self) -> int:
        return self.finalized

    async def block_time(self) -> float:
        # Same derivation as production: the chain's Aura.SlotDuration constant.
        return int(await self.constant("Aura", "SlotDuration")) / 1000.0

    async def spec_version(self, block_hash: Optional[str] = None) -> int:
        return self.runtime_spec_version

    async def get_block(
        self, block_number: Optional[int] = None, block_hash: Optional[str] = None
    ) -> Optional[dict]:
        number = self.block if block_number is None else block_number
        ms = await self.query("Timestamp", "Now")
        return {
            "header": {"number": number, "hash": await self.block_hash(number)},
            "extrinsics": [{"call": {"call_module": "Timestamp", "call_args": [{"value": ms}]}}],
        }

    async def query(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> Any:
        item = (module, storage_function)
        entries = self._storage.get(item, {})
        key = _key(params)
        if key in entries:
            return entries[key]
        if item in self._storage_defaults:
            return self._storage_defaults[item]
        if item in self.missing_storage:
            raise StorageFunctionNotFound(f"{module}.{storage_function}")
        return DEFAULT_STORAGE.get(item)

    async def storage_exists(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> bool:
        item = (module, storage_function)
        if item in self.missing_storage:
            raise StorageFunctionNotFound(f"{module}.{storage_function}")
        return self._storage.get(item, {}).get(_key(params)) is not None

    async def map_has_entries(
        self,
        module: str,
        storage_function: str,
        params: list,
        block_hash: Optional[str] = None,
    ) -> bool:
        item = (module, storage_function)
        prefix = _key(params)
        return bool(self._maps.get(item)) or any(
            key[: len(prefix)] == prefix for key in self._storage.get(item, {})
        )

    async def query_map(
        self,
        module: str,
        storage_function: str,
        params: Optional[list] = None,
        block_hash: Optional[str] = None,
    ) -> list[tuple[Any, Any]]:
        item = (module, storage_function)
        if item in self._maps:
            pairs = list(self._maps[item])
            if not params:
                return pairs
            # Keys seeded in full are filtered by the prefix and returned without it.
            prefix = tuple(params)
            return [
                (rest[0] if len(rest) == 1 else rest, value)
                if isinstance(key, tuple)
                and key[: len(prefix)] == prefix
                and (rest := key[len(prefix) :])
                else (key, value)
                for key, value in pairs
                if not isinstance(key, tuple)
                or len(key) <= len(prefix)
                or key[: len(prefix)] == prefix
            ]
        # Seeded point entries double as map contents (single-key maps only).
        return [
            (key[0] if len(key) == 1 else key, value)
            for key, value in self._storage.get(item, {}).items()
        ]

    async def query_batch(
        self,
        module: str,
        storage_function: str,
        param_sets: list[list],
        block_hash: Optional[str] = None,
    ) -> list[Any]:
        return [await self.query(module, storage_function, list(p)) for p in param_sets]

    async def runtime_call(
        self, api: str, method: str, params: list, block_hash: Optional[str] = None
    ) -> Any:
        if (api, method) not in self._runtime and (api, method) in self.missing_runtime:
            raise RuntimeApiNotFound(f"{api}.{method}")
        value = self._runtime.get((api, method))
        return value(params) if callable(value) else value

    async def constant(self, module: str, name: str, block_hash: Optional[str] = None) -> Any:
        return self._constants.get((module, name))

    async def decode_scale(self, type_string: str, data: Any) -> Any:
        raise NotImplementedError(
            "FakeSubstrate has no runtime metadata; seed decode results explicitly "
            "or test decoding against the golden codec fixtures."
        )

    async def blocks(self, *, finalized: bool = False) -> AsyncIterator[dict]:
        # A short, terminating stream: three consecutive heads.
        for offset in range(3):
            number = self.block + offset
            yield {"header": {"number": number, "parentHash": f"0x{number - 1:064x}"}}

    async def events(self, block_hash: Optional[str] = None) -> list[dict]:
        block = self.block if block_hash is None else int(block_hash, 16)
        return list(self._events.get(block, []))

    # -- calls and fees ----------------------------------------------------------

    async def compose(self, call) -> ComposedCall:
        if isinstance(call, ComposedCall):
            return call
        module, function, params = call
        return ComposedCall(module, function, params)

    async def estimate_fee(self, call, keypair, *, period=DEFAULT_ERA_PERIOD) -> Balance:
        return self.fee

    async def estimate_shielded_carrier_fee(
        self, call, keypair, *, period: int, carrier_real=None, carrier_proxy_type=None
    ) -> Balance:
        from bittensor._transport.extrinsics import shielded_ciphertext_size

        # Mirror this fake's sign_extrinsic representation without asking a signer.
        inner = repr((call, keypair.ss58_address, self._nonces[keypair.ss58_address] + 1)).encode()
        carrier = ComposedCall(
            "MevShield",
            "submit_encrypted",
            {"ciphertext": bytes(shielded_ciphertext_size(len(inner)))},
        )
        if carrier_real is not None:
            carrier = ComposedCall(
                "Proxy",
                "proxy",
                {"real": carrier_real, "force_proxy_type": carrier_proxy_type, "call": carrier},
            )
        return await self.estimate_fee(carrier, keypair)

    async def estimate_weight(self, call, keypair, *, period: Optional[int] = None) -> dict:
        del period
        return dict(self.weight)

    async def account_next_index(self, address: str) -> int:
        return self._nonces[address]

    # -- writes -------------------------------------------------------------------

    async def mev_next_key(self) -> Optional[tuple[bytes, int]]:
        return None if self.mev_key is None else (self.mev_key, self.block + 3)

    async def prepare_hashed_snapshot(
        self, keypair, *, reserve_nonces=False, call=None
    ) -> HashedSigningSnapshot:
        from bittensor.hashed import descriptor_bytes, raw_bytes
        from bittensor.sp_core import PQ_CRYPTO_TYPES, is_stateless_pq

        if is_stateless_pq(keypair):
            descriptor = bytes(keypair.hashed_descriptor)
            return HashedSigningSnapshot(
                await self.block_hash(self.finalized),
                keypair.ss58_address,
                keypair.crypto_type,
                descriptor,
                0,
                descriptor[2:],
                self._nonces[keypair.ss58_address],
            )
        registry = "MlDsaAccounts" if keypair.crypto_type in PQ_CRYPTO_TYPES else "Accounts"
        record = await self.query("HashedAccounts", registry, [keypair.ss58_address])
        generation = int(record["generation"]) if record else keypair.hashed_generation
        return HashedSigningSnapshot(
            await self.block_hash(self.finalized),
            keypair.ss58_address,
            keypair.crypto_type,
            descriptor_bytes(record["descriptor"]) if record else bytes(keypair.hashed_descriptor),
            generation,
            raw_bytes(record["commitment"]) if record else bytes(keypair.hashed_current_commitment),
            self._nonces[keypair.ss58_address],
        )

    async def reserve_nonce_pair(self, address: str) -> int:
        return self._nonces[address]

    def release_nonce_reservation(self, address: str, first: int, count: int) -> None:
        pass

    async def sign_extrinsic(
        self,
        call,
        keypair,
        *,
        nonce: int,
        period: int,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        hashed_generation_offset: int = 0,
        expected_spec_version: int | None = None,
        shield_nonce_reserved: bool = False,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
    ) -> tuple[bytes, str]:
        if expected_spec_version is not None and expected_spec_version != self.runtime_spec_version:
            raise ValueError("signing runtime changed")
        if hashed_signing_snapshot is not None:
            if self._nonces[keypair.ss58_address] != hashed_signing_snapshot.nonce:
                raise ValueError("hashed signing snapshot has a stale nonce")
            if nonce != hashed_signing_snapshot.nonce + hashed_generation_offset:
                raise ValueError("hashed signing snapshot nonce does not match the inner offset")
        payload = repr((call, keypair.ss58_address, nonce)).encode()
        return payload, "0x" + payload.hex()[:64].ljust(64, "0")

    async def find_extrinsic(self, extrinsic_hash: str, block_hash: str):
        """Shielded inner receipts: pop a queued inner result, else succeed
        immediately (the decrypted inner extrinsic lands in the carrier's block)."""
        if self.inner_results:
            return self.inner_results.pop(0)
        return success_result(self.block)

    def _next_result(self) -> ExtrinsicResult:
        if self.pending_results:
            return self.pending_results.pop(0)
        return success_result(self.block)

    async def submit(
        self,
        call,
        keypair,
        *,
        nonce: Optional[int] = None,
        period: Optional[int] = None,
        era_start: Optional[int] = None,
        era_start_hash: Optional[str] = None,
        hashed_signing_snapshot: Optional[HashedSigningSnapshot] = None,
        shield_key_expires_at: Optional[int] = None,
        shield_key: Optional[bytes] = None,
        shield_nonce_reserved: bool = False,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        options = {"nonce": nonce, "period": period}
        if era_start is not None:
            options["era_start"] = era_start
        if era_start_hash is not None:
            options["era_start_hash"] = era_start_hash
        if shield_key_expires_at is not None:
            options["shield_key_expires_at"] = shield_key_expires_at
        if hashed_signing_snapshot is not None:
            if (
                self._nonces[keypair.ss58_address] != hashed_signing_snapshot.nonce
                or nonce != hashed_signing_snapshot.nonce
            ):
                raise ValueError("hashed signing snapshot has a stale nonce")
            options["hashed_signing_snapshot"] = hashed_signing_snapshot
        self.submissions.append((call, keypair.ss58_address, options))
        self._nonces[keypair.ss58_address] += 1
        self.block += 1
        return self._next_result()

    async def submit_signed(
        self,
        extrinsic,
        keypair,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        self.submissions.append((extrinsic, keypair.ss58_address, {"signed": True}))
        self.block += 1
        return self._next_result()

    # -- multisig -------------------------------------------------------------------

    def multisig_account(
        self, signatories: list[str], threshold: int, *, account_mode="legacy"
    ) -> MultisigAccount:
        # Real derivation — pure local crypto, no chain involved.
        return codec_mod.multisig_account(signatories, threshold, account_mode=account_mode)

    async def submit_multisig(
        self,
        call,
        keypair,
        multisig_account: MultisigAccount,
        *,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        self.submissions.append(
            (call, keypair.ss58_address, {"multisig": multisig_account.ss58_address})
        )
        self.block += 1
        return self._next_result()
