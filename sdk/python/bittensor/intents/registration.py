"""Registration and subnet-lifecycle intents."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field, replace
from decimal import Decimal
from functools import partial
from typing import Any, Optional, cast

from .._generated import calls
from .._generated import storage as st
from .._pinned import compose_staking_call
from ..balance import Balance
from ._money import UNBOUNDED, Money, Spend, tao_amount
from ._root_claim_fee import (
    quote_root_claim_fee,
    root_claim_admission,
    root_claim_reserve,
)
from .base import Intent, IntentPreflight
from .registry import register
from .staking import DEFAULT_RATE_TOLERANCE, _check_rate_tolerance

# CollateralLockShare is u16 where 65535 = 100%. Matches the chain's
# `get_collateral_lock_share_float` / `get_collateral_requirement_tao`.
_U16_MAX = 65535


async def neuron_registration_split(substrate, netuid: int) -> tuple[Balance, Balance]:
    """Split the current registration price into (burn, lock) TAO shares.

    ``Burn`` is the full floating registration price. The subnet's
    ``CollateralLockShare`` (p) locks ``p * price`` as miner collateral and
    burns the rest. Root (netuid 0) has no collateral path: the full price
    is the burn share and lock is zero.
    """
    if netuid == 0:
        cost_raw = await substrate.query(*st.SubtensorModule.Burn, [netuid])
        return Balance.from_rao(int(cost_raw or 0)), Balance.from_rao(0)
    cost_raw, share_raw = await asyncio.gather(
        substrate.query(*st.SubtensorModule.Burn, [netuid]),
        substrate.query(*st.SubtensorModule.CollateralLockShare, [netuid]),
    )
    cost_rao = int(cost_raw or 0)
    lock_rao = (cost_rao * int(share_raw or 0)) // _U16_MAX
    return Balance.from_rao(cost_rao - lock_rao), Balance.from_rao(lock_rao)


def _limit_at_price(cost_rao: int, tolerance: float) -> int:
    return int(cost_rao * (1 + Decimal(str(tolerance))))


async def _registration_limit_rao(substrate, netuid: int, tolerance: float) -> int:
    cost_raw = await substrate.query(*st.SubtensorModule.Burn, [netuid])
    return _limit_at_price(int(cost_raw), tolerance)


def _registration_split_suffix(burn: Balance, lock: Balance) -> str:
    lock_part = str(lock) if lock.rao else "none"
    return f"burn {burn} · lock {lock_part}"


@register
@dataclass
class PowRegister(Intent):
    """Register using an owner-enabled proof instead of TAO.

    Direct submission with zero tip pays no transaction fee, burn or initial
    collateral purchase. Root is excluded. The proof binds the subnet, signing
    coldkey and hotkey; reused or stale challenge blocks are rejected. A full
    subnet applies ordinary pruning and immunity rules. Mine a fresh intent
    with ``client.mine_pow_registration`` and submit it promptly.
    """

    op = "pow_register"
    signer = "coldkey"
    wraps = (("SubtensorModule", "pow_register"),)
    mev_shield_default = False

    netuid: int = field(metadata={"help": "Non-root subnet with PoW enabled."})
    work_block: int = field(metadata={"help": "Recent block used for the challenge."})
    nonce: int = field(metadata={"help": "Unsigned 64-bit solution nonce."})
    work_hex: str = field(metadata={"help": "32-byte registration seal, encoded as hex."})
    hotkey_ss58: Optional[str] = field(default=None, metadata={"help": "Hotkey receiving the UID."})

    mining_workers: int = field(
        default=4, metadata={"help": "Workers when the CLI refreshes an expired proof."}
    )
    mining_timeout: float = field(
        default=300, metadata={"help": "Seconds allowed for CLI proof refresh."}
    )

    mining_backend: str = field(default="auto", metadata={"help": "auto, gpu, or cpu mining."})
    mining_device_ids: Optional[list[int]] = field(
        default=None, metadata={"help": "GPU device ids, or all discovered GPUs."}
    )

    async def build(self, substrate, wallet: Any):
        work = bytes.fromhex(self.work_hex.removeprefix("0x"))
        if len(work) != 32 or not 0 <= self.nonce < 1 << 64:
            raise ValueError("PoW requires a 32-byte seal and a u64 nonce")
        if not 0 < self.netuid < 65536 or not 0 <= self.work_block < 1 << 64:
            raise ValueError("PoW requires a non-root u16 netuid and a u64 work block")
        return await substrate.compose(
            calls.SubtensorModule.pow_register(
                netuid=self.netuid,
                work_block=self.work_block,
                nonce=self.nonce,
                work=list(work),
                hotkey=self.hotkey_address(wallet, self.hotkey_ss58),
            )
        )

    def summary(self) -> str:
        return f"PoW register {self.hotkey_ss58 or 'wallet hotkey'} on netuid {self.netuid}"

    async def effects(self, substrate, signer_address: str) -> list[str]:
        return [
            self.summary(),
            "no TAO registration burn or upfront collateral purchase",
            "direct submission with zero tip has no transaction fee",
        ]


@register
@dataclass
class BurnedRegister(Intent):
    """Register a hotkey on a subnet by paying the registration cost.

    Pays the subnet's current floating registration cost from the signing
    coldkey and assigns the hotkey a UID. When the subnet's collateral lock
    share (p) is zero, the full cost is burned/recycled. When p > 0, the
    ``(1 - p)`` share is burned and the ``p`` share is staked to the hotkey and
    locked as miner collateral (released only through earned emission). The
    call fails with ``RegistrationPriceLimitExceeded`` instead of paying a cost
    above ``max_burn_tao``; when that is omitted, the limit is the current cost
    plus ``rate_tolerance`` (5% by default). A configured spend cap blocks the
    call unless ``max_burn_tao`` bounds it. Fails with
    ``SubNetRegistrationDisabled`` while the subnet's ``registration_allowed``
    toggle is off. On a full subnet, registering evicts the non-immune neuron
    with the lowest emission (ties broken by older registration block, then
    lower UID), and the new UID can itself be evicted once its immunity
    period ends. Use ``root_register`` instead for the root network
    (netuid 0).
    """

    op = "burned_register"
    signer = "coldkey"
    wraps = (("SubtensorModule", "register_limit"),)
    mev_shield_default = True
    # Registration can buy the collateral share through the AMM; keep the
    # mempool entry encrypted so a delayed inclusion cannot be sandwiched
    # into a worse fill against the runtime's 5% collateral limit.
    mev_shield_required = True

    netuid: int = field(metadata={"help": "Subnet to register on."})
    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={"help": "Hotkey that receives the UID; defaults to the wallet's hotkey."},
    )
    max_burn_tao: Optional[Money] = field(
        default=None,
        metadata={
            "help": "Maximum registration cost accepted, burn plus collateral requirement; "
            "the call fails rather than paying more. Defaults to the current cost plus "
            "`rate_tolerance`."
        },
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE,
        metadata={
            "help": "Maximum cost rise accepted when `max_burn_tao` is omitted, as a "
            "fraction (0.05 = 5%). Ignored when `max_burn_tao` is given."
        },
    )

    def __post_init__(self):
        if self.max_burn_tao is not None:
            self.max_burn_tao = tao_amount(self.max_burn_tao)
        _check_rate_tolerance(self.rate_tolerance, can_disable=False)

    def pin_limit(self, price: Balance) -> BurnedRegister:
        if self.max_burn_tao is not None:
            return self
        return replace(
            self, max_burn_tao=Balance.from_rao(_limit_at_price(price.rao, self.rate_tolerance))
        )

    async def build(self, substrate, wallet: Any):
        hotkey = self.hotkey_address(wallet, self.hotkey_ss58)
        params = dict(netuid=self.netuid, hotkey=hotkey)
        derived = {}
        if self.max_burn_tao is not None:
            params["limit_price"] = cast(Balance, self.max_burn_tao).rao
        else:
            derived["limit_price"] = partial(
                _registration_limit_rao, substrate, self.netuid, self.rate_tolerance
            )
        return await compose_staking_call(substrate, "register_limit", params, derived=derived)

    def summary(self) -> str:
        target = self.hotkey_ss58 or "wallet hotkey"
        note = (
            f"fails above {self.max_burn_tao}"
            if self.max_burn_tao is not None
            else f"fails if cost rises >{self.rate_tolerance:.2%}"
        )
        return f"register {target} on netuid {self.netuid} (burned/collateral; {note})"

    async def effects(self, substrate, signer_address: str) -> list[str]:
        burn, lock = await neuron_registration_split(substrate, self.netuid)
        lock_line = (
            f"lock {lock} as miner collateral" if lock.rao else "lock none (full cost is burned)"
        )
        return [
            self.summary(),
            f"burn {burn} (destroyed)",
            lock_line,
        ]

    def spend(self) -> Spend:
        # The chain charges at most the limit. A derived limit isn't known
        # without a read, so a spend cap must block until max_burn_tao is given.
        if self.max_burn_tao is not None:
            return cast(Balance, self.max_burn_tao)
        return UNBOUNDED


def has_burned_registration(spec: dict, *, implicit_only: bool = False) -> bool:
    op = spec.get("op")
    if op == "burned_register":
        return not implicit_only or spec.get("max_burn_tao") is None
    if op == "batch":
        return any(
            has_burned_registration(child, implicit_only=implicit_only)
            for child in spec.get("intents", ())
        )
    if op in {"multisig_execute", "multisig_threshold_1", "multisig_approve"}:
        return has_burned_registration(spec.get("call") or {}, implicit_only=implicit_only)
    return False


def needs_explicit_burn_limit(intent: Intent) -> bool:
    if isinstance(intent, BurnedRegister):
        return intent.max_burn_tao is None
    if intent.op == "batch":
        return has_burned_registration(
            {"op": "batch", "intents": intent.intents}, implicit_only=True
        )
    if intent.op in {
        "multisig_execute",
        "multisig_threshold_1",
        "multisig_approve",
    }:
        spec = getattr(intent, "call", None)
        return spec is not None and has_burned_registration(spec, implicit_only=True)
    return False


@register
@dataclass
class RegisterSubnet(Intent):
    """Create a new subnet owned by the signing coldkey.

    Registers a brand-new subnet with the signing coldkey as its owner and the
    wallet's hotkey as the subnet-owner hotkey. The network registration cost —
    potentially thousands of TAO — is taken from the coldkey; it doubles after
    each new subnet registration and decays linearly back over the lock
    reduction interval, and is only known at execution time, so a configured
    spend cap blocks this call until raised. The full cost becomes the new
    subnet's initial TAO pool reserve — a sunk cost, not a refundable deposit.
    Network registrations are rate-limited per coldkey. If capacity is
    available, the subnet is created in the registration block. If the chain
    is at its subnet limit, registration first queues while the non-immune
    subnet with the lowest EMA price is dissolved across idle block time; SDK
    execution waits for the matching ``NetworkAdded`` event before returning
    by default. The result's ``registration_mode`` distinguishes the two paths
    and ``netuid`` is the subnet actually assigned.
    The new subnet starts inactive: call ``start_call`` once the chain's
    activation delay has passed to activate trading and epoch emission. The
    pool-side TAO emission-share flag (``SubnetEmissionEnabled``) starts on
    for new registrations; root can still disable it later. This is a major,
    expensive commitment — check the current cost before sending.
    """

    op = "register_subnet"
    signer = "coldkey"
    wraps = (("SubtensorModule", "register_network"),)

    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={
            "help": "Subnet-owner hotkey for the new subnet; defaults to the wallet's hotkey."
        },
    )

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.SubtensorModule.register_network(
                hotkey=self.hotkey_address(wallet, self.hotkey_ss58)
            )
        )

    def summary(self) -> str:
        return "register a new subnet"

    def spend(self) -> Spend:
        # Locks/burns the network registration cost (can be thousands of TAO).
        return UNBOUNDED


@register
@dataclass
class StartCall(Intent):
    """Activate a subnet (subtoken trading, epochs) as its owner.

    Flips a freshly registered subnet from inactive to active: the subnet
    token becomes tradable and alpha emission into the subnet's epochs
    begins. New registrations already start with the root-gated pool-side
    TAO emission-share flag on; ``start_call`` is still required before the
    subnet enters the emission schedule. Owner-only, callable once per
    subnet, and only after the chain's minimum delay since registration —
    calling too early fails. Until this is called the subnet earns nothing,
    so run it as soon as the delay allows.
    """

    op = "start_call"
    signer = "coldkey"
    origin = "subnet_owner"
    wraps = (("SubtensorModule", "start_call"),)

    netuid: int = field(metadata={"help": "Subnet to activate; the signer must be its owner."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.SubtensorModule.start_call(netuid=self.netuid))

    def summary(self) -> str:
        return f"activate subnet {self.netuid}"


@register
@dataclass
class RootRegister(Intent):
    """Register a hotkey on the root network (netuid 0).

    Joins the hotkey to the root network, the TAO staking pool (netuid 0 has
    no miners and no alpha; validators register here to receive root stake).
    Admission is burn-based, like subnet registration: the coldkey pays the
    root burn price (recycled out of issuance, demand-priced — each
    registration bumps it and it decays back toward the floor). No prior
    stake is required, but root slots are limited: joining a full root
    network evicts the lowest-staked non-immune member
    (``ImmunityPeriod``). If every seat is still immune, registration
    fails with ``NoNeuronIdAvailable``. A seat is only held by keeping
    stake behind the hotkey after that window. Root registrations are
    also capped per block (``max_registrations_per_block``) and per
    interval (three times ``target_registrations_per_interval``); hitting
    either cap fails until the window passes. After a successful
    registration the hotkey is auto-childkeyed to every existing subnet
    owner (full proportion) unless the validator opted out of auto parent
    delegation. Use ``burned_register`` for ordinary subnets.
    """

    op = "root_register"
    signer = "coldkey"
    wraps = (("SubtensorModule", "root_register"),)
    # Docs: the friendly path is the dedicated root register command
    # (`btcli subnets register --netuid 0` routes here too).
    cli_example = "btcli root register"

    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={
            "help": "Hotkey to register on the root network; defaults to the wallet's hotkey."
        },
    )

    async def build(self, substrate, wallet: Any):
        hotkey = self.hotkey_address(wallet, self.hotkey_ss58)
        return await substrate.compose(calls.SubtensorModule.root_register(hotkey=hotkey))

    def summary(self) -> str:
        return f"register {self.hotkey_ss58 or 'wallet hotkey'} on the root network"

    async def effects(self, substrate, signer_address: str) -> list[str]:
        burn, _lock = await neuron_registration_split(substrate, 0)
        return [
            self.summary(),
            f"burn {burn} (recycled into issuance)",
            "lock none",
            "auto-childkey to every subnet owner unless opted out",
        ]

    def spend(self) -> Spend:
        # Burns the demand-priced root registration cost, known only at execution.
        return UNBOUNDED

    def touches_netuids(self) -> list[int]:
        return [0]

    def affects_all_subnets(self) -> bool:
        # Registration auto-childkeys the hotkey to every subnet owner.
        return True


class _RootClaimIntent(Intent):
    """Shared, fail-closed root-claim admission and best-effort fee preview."""

    def _claim_hotkeys(self) -> Optional[list[str]]:
        raise NotImplementedError

    def _claim_call(self):
        raise NotImplementedError

    async def _claim_preflight(
        self,
        substrate,
        dispatch_origin: str,
        fee_payer: str,
        *,
        call: Any = None,
    ) -> IntentPreflight:
        hotkeys = self._claim_hotkeys()
        try:
            admission = await root_claim_admission(
                substrate,
                dispatch_origin,
                hotkeys=hotkeys,
            )
        except Exception as error:
            return IntentPreflight(
                effects=[self.summary()],
                warnings=[],
                blocks=[
                    "could not verify the root claim's fixed admission budget; "
                    f"refusing to risk the unreduced declared fee ({error})"
                ],
            )

        admission_blocks = admission.blocks()
        if admission_blocks:
            return IntentPreflight(
                effects=[self.summary()],
                warnings=[],
                blocks=admission_blocks,
            )

        async def compose():
            return await substrate.compose(self._claim_call())

        try:
            reserve = await root_claim_reserve(
                substrate,
                fee_payer,
                compose=compose,
                call=call,
                declared_work=admission.limit,
            )
        except Exception as error:
            return IntentPreflight(
                effects=[self.summary()],
                warnings=[],
                blocks=[
                    "could not verify the root claim's reserved fee and free TAO; "
                    f"refusing to risk the unreduced declared fee ({error})"
                ],
            )

        quote = await quote_root_claim_fee(
            substrate,
            dispatch_origin,
            fee_payer_address=fee_payer,
            hotkeys=hotkeys,
            compose=compose,
            call=call,
            admission=admission,
            reserve=reserve,
        )
        if quote is None:
            return IntentPreflight(
                effects=[self.summary()],
                warnings=[],
                blocks=reserve.blocks(),
                required_free=reserve.reserved,
                available_free=reserve.free,
                estimated_fee=reserve.reserved if reserve.exact else None,
            )
        return IntentPreflight(
            effects=[self.summary(), *quote.effects()],
            warnings=quote.warnings(),
            blocks=quote.blocks(),
            required_free=quote.reserved,
            available_free=quote.free,
            estimated_fee=quote.reserved if reserve.exact else None,
            facts=quote.facts(),
        )

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        return await self._claim_preflight(
            substrate,
            dispatch_origin,
            fee_payer,
            call=call,
        )

    async def effects(self, substrate, signer_address: str) -> list[str]:
        return (await self._claim_preflight(substrate, signer_address, signer_address)).effects

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return (await self._claim_preflight(substrate, signer_address, signer_address)).warnings

    async def blocks(self, substrate, signer_address: str) -> list[str]:
        return (await self._claim_preflight(substrate, signer_address, signer_address)).blocks


@register
@dataclass
class ClaimRoot(_RootClaimIntent):
    """Redeem accrued root dividends across every validator for the coldkey.

    Root dividends accrue as shares of each validator's basket — an
    escrowed index fund of subnet alpha built from the validator's root
    dividends, each held on the subnet it was earned on (the validator
    reshapes it only with ``swap_basket``). This call
    redeems the signing coldkey's owed shares on every validator it
    root-stakes to. The ``subnets`` argument is retained for call-data
    compatibility with pre-basket clients and is ignored — baskets have no
    per-subnet claim selection.

    Prefer :class:`ClaimRootWithHotkey` to claim a single validator.

    Since spec 468 each fund's dust rows are left unsold (a row worth less
    than ``min(1 TAO, 0.1% of the fund's anchored NAV)``, or one where this
    claimant's slice is worth less than 0.0001 TAO, when that slice is at most
    the 0.01 TAO forfeit cap); the whole entitlement is settled, so those
    slices stay in the fund for the remaining holders. A
    claim that is admitted and then fails pays for the work it did, not the
    declared envelope.

    ``plan`` (and ``btcli root claim --dry-run``) estimates the reserved
    inclusion fee versus the fee that will actually settle, compares that
    spent fee to accrued yield, warns when the claim loses money, and
    refuses when free TAO cannot cover the reserve.
    """

    op = "claim_root"
    signer = "coldkey"
    wraps = (("SubtensorModule", "claim_root"),)

    subnets: list[int] = field(
        default_factory=lambda: [0],
        metadata={
            "help": "Ignored (kept for old-client call-data compatibility). "
            "Pass any non-empty netuid list; baskets claim fund-level."
        },
    )

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.SubtensorModule.claim_root(subnets=self.subnets))

    def summary(self) -> str:
        return "claim root dividends on all validators (redeem basket shares to root stake)"

    def _claim_hotkeys(self) -> Optional[list[str]]:
        return None

    def _claim_call(self):
        return calls.SubtensorModule.claim_root(subnets=self.subnets)


@register
@dataclass
class ClaimRootWithHotkey(_RootClaimIntent):
    """Redeem accrued root dividends (basket shares) for one validator.

    Redeems the signing coldkey's owed shares on the given validator only:
    that basket pays out pro-rata (subnet alpha holdings are sold to TAO at
    the current pool price) and the proceeds are staked back to root on the
    same validator. Other validators' accrued yield is left untouched.
    Claims whose estimated payout is below the chain's claim threshold
    (see ``root_claim_threshold``) are silently skipped and keep accruing.
    Orphaned dust holdings in the basket (subnets outside the validator's
    current weight vector, worth less than the same threshold) are
    consolidated into the fund's root (TAO) slot as a side effect, so the
    per-holding claim fee shrinks over time; curated positions are left to
    compound. Since spec 468 a claim also leaves dust rows unsold: a holding
    worth less than ``min(1 TAO, 0.1% of the fund's anchored NAV)``, or one
    where this claimant's own slice is worth less than 0.0001 TAO, is neither
    sold nor paid — provided the slice is worth at most 0.01 TAO (the forfeit
    cap; bigger slices of small rows are sold as before). The whole
    entitlement is still settled, so those slices stay in the fund for the
    remaining holders (event ``BasketClaimDustSkipped``). The transaction fee is charged by work
    actually done: holdings redeemed pay full weight, holdings merely scanned
    (including skipped dust rows) pay a small per-row cost, and a claim that
    is admitted and then fails pays for the work it did rather than the
    declared envelope. Since runtime 495 the chain
    reserves weight for this validator's own fund: its stored basket rows and
    its queued dividend credits, up to a fund of 258 claim units (256 subnets,
    the root cash slot and the validator). It refunds the unused part after.
    A runtime before 495 admits a fund of 130 claim units; the check before
    signing uses the limit of the connected runtime.
    A larger fund is refused with ``RootClaimTooHeavy``. So is a claim that
    follows, in the same transaction (a batch, for example), a ``swap_basket``
    buy or a hotkey swap that gave the fund a new row: send that claim in a
    later transaction.
    ``plan`` and ``btcli root claim --dry-run`` show reserved versus spent,
    warn when the spent fee exceeds accrued yield, and refuse when free
    TAO cannot cover the reserve.
    Preview per-validator payouts with ``root_basket_owed_breakdown``.
    """

    op = "claim_root_with_hotkey"
    signer = "coldkey"
    wraps = (("SubtensorModule", "claim_root_with_hotkey"),)

    hotkey_ss58: str = field(
        metadata={"help": "Validator whose accrued basket yield to claim."},
    )

    async def build(self, substrate, wallet: Any):
        hotkey = self.hotkey_address(wallet, self.hotkey_ss58)
        return await substrate.compose(calls.SubtensorModule.claim_root_with_hotkey(hotkey=hotkey))

    def summary(self) -> str:
        return f"claim root dividends on {self.hotkey_ss58} (redeem basket shares to root stake)"

    def _claim_hotkeys(self) -> Optional[list[str]]:
        return [self.hotkey_ss58]

    def _claim_call(self):
        return calls.SubtensorModule.claim_root_with_hotkey(hotkey=self.hotkey_ss58)


@register
@dataclass
class SwapHotkey(Intent):
    """Swap a hotkey for a new one (all subnets, or one netuid).

    Re-keys the neuron identity: the old hotkey's registrations, stake, and
    history move to ``new_hotkey_ss58``, either everywhere (``netuid`` omitted)
    or on a single subnet. The all-subnets swap recycles 0.1 TAO from the
    coldkey; the per-subnet swap recycles 0.001 TAO. Both respect a
    7,200-block (one day) per-(subnet, coldkey) cooldown — the all-subnets
    swap checks and records it on every subnet the old hotkey participates
    in. The old hotkey stops earning immediately, so update running
    miners/validators to sign with the new key at the same time. The new
    hotkey must not already be registered where the swap applies, so plan
    the change rather than iterating. This wraps the legacy ``swap_hotkey``
    extrinsic, deprecated on chain in favor of ``swap_hotkey_v2``;
    behavior is identical to ``swap_hotkey_v2`` with ``keep_stake=false``
    (stake moves to the new hotkey). This rotates a leaked hotkey without
    touching the coldkey; a compromised coldkey needs a coldkey swap
    instead.
    """

    op = "swap_hotkey"
    signer = "coldkey"
    wraps = (("SubtensorModule", "swap_hotkey"),)

    new_hotkey_ss58: str = field(
        metadata={
            "help": "Replacement hotkey that takes over the old hotkey's registrations and stake."
        }
    )
    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={"help": "Hotkey being replaced; defaults to the wallet's hotkey."},
    )
    netuid: Optional[int] = field(
        default=None,
        metadata={"help": "Limit the swap to this subnet; omit to swap across all subnets."},
    )

    async def build(self, substrate, wallet: Any):
        old = self.hotkey_address(wallet, self.hotkey_ss58)
        return await substrate.compose(
            calls.SubtensorModule.swap_hotkey(
                hotkey=old, new_hotkey=self.new_hotkey_ss58, netuid=self.netuid
            )
        )

    def summary(self) -> str:
        scope = f"netuid {self.netuid}" if self.netuid is not None else "all subnets"
        return f"swap hotkey to {self.new_hotkey_ss58} ({scope})"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return ["re-keys the neuron identity; the old hotkey stops earning"]
