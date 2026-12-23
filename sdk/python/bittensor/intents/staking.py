"""Staking intents: add, remove, and move stake."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from functools import partial
from typing import Any, ClassVar, Optional, cast

from .._generated import calls, constants
from .._generated import storage as st
from .._generated.runtime_apis import BetaBasketRuntimeApi, StakeInfoRuntimeApi, SwapRuntimeApi
from .._pinned import approved_staking_amount, compose_staking_call
from .._policy import evaluate_policy
from ..balance import Balance
from ..result import BittensorError
from ..signing import public_view
from ._money import ALL, Money, alpha_amount, beta_amount, call_amount
from ._shared import policy_arguments
from .base import BuiltCall, Intent, IntentPreflight
from .registry import register

# Default slippage-protection tolerance: the pool price may move at most this
# fraction from the price observed at build time before the call stops filling.
DEFAULT_RATE_TOLERANCE = 0.05


@register
@dataclass
class SetRejectStakingHotkeyGrowth(Intent):
    """Refuse new staking hotkeys introduced by other accounts.

    Off by default. Incoming transfers can still use hotkeys already listed or
    owned by the receiver. A subnet hotkey swap renames an existing entry when
    possible; otherwise the receiver's stake stays on the old hotkey. The flag
    follows a coldkey swap and does not move funds. The coldkey's own staking
    actions remain subject to the overall 256-entry cap.
    """

    op = "set_reject_staking_hotkey_growth"
    signer = "coldkey"
    wraps = (("SubtensorModule", "set_reject_staking_hotkey_growth"),)

    enabled: bool = field(
        metadata={
            "help": (
                "True to refuse third-party staking-list growth; false to allow it "
                "up to the third-party cap."
            )
        }
    )

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        action = "reject" if self.enabled else "allow"
        return f"{action} staking-hotkey list growth caused by other accounts"


NETUID_HELP = "Subnet the stake lives on (netuid 0 is the root network)."

STAKE_HOTKEY_HELP = "Hotkey the stake is held on (the validator backing the position)."

ORIGIN_NETUID_HELP = "Subnet the stake currently sits on."

DEST_NETUID_HELP = (
    "Subnet the stake ends up on. When it differs from the origin, the position is "
    "swapped through both subnet pools, which can incur slippage on each leg."
)

LIMIT_PRICE_HELP = (
    "Worst pool price you will accept for the swap. The call fails (or fills "
    "partially when allow-partial is set) instead of executing beyond this price."
)

ALLOW_PARTIAL_HELP = (
    "Execute whatever portion fits within the limit price and drop the remainder, "
    "instead of failing the whole call when the limit would be breached."
)

SLIPPAGE_PROTECTION_HELP = (
    "Bound the price the swap may execute at (on by default): the call fails "
    "(`SlippageTooHigh`) instead of filling once the pool price moves more than "
    "`rate_tolerance` from the price at submission. Disable to execute at any price."
)

RATE_TOLERANCE_HELP = (
    "Maximum price move slippage protection accepts, as a fraction (0.05 = 5%). "
    "Ignored when slippage protection is disabled."
)


def _staking_route(op, args, *, hotkey=None, origin_hotkey=None, amount=None):
    try:
        return evaluate_policy(
            "financial.staking_decision",
            {
                "op": op,
                "args": args,
                "hotkey": hotkey,
                "origin_hotkey": origin_hotkey,
                "amount": amount,
            },
        )
    except (ValueError, TypeError) as error:
        raise BittensorError(
            str(error).replace("claim is only valid", "claim=True is only valid")
        ) from None


async def _compose_policy_staking(
    substrate, op, args, *, hotkey=None, origin_hotkey=None, amount=None, derived=None
):
    """Adapt core call shapes while preserving approved replay values and lazy reads."""
    route = _staking_route(op, args, hotkey=hotkey, origin_hotkey=origin_hotkey, amount=amount)
    limit = args.get("limit_price_rao", 0) if route["explicit_limit"] else 0
    if op == "stake_burn" and args.get("limit_price") is not None:
        limit = args["limit_price"]
    try:
        result = evaluate_policy(
            "financial.staking_call",
            {
                "op": op,
                "args": args,
                "hotkey": hotkey,
                "origin_hotkey": origin_hotkey,
                "amount": amount,
                "limit_price": limit,
            },
        )
    except (ValueError, TypeError) as error:
        raise BittensorError(str(error)) from None
    descriptor = result["call"]
    for path in result["integer_paths"]:
        parent = descriptor
        for key in path[:-1]:
            parent = parent[key]
        parent[path[-1]] = int(parent[path[-1]])

    async def compose(call):
        if call["pallet"] == "Utility":
            children = [await compose(child) for child in call["params"]["calls"]]
            return await substrate.compose(calls.Utility.batch_all(calls=children))
        params = dict(call["params"])
        lazy = {key: value for key, value in (derived or {}).items() if key in params}
        for key in lazy:
            del params[key]
        return await compose_staking_call(substrate, call["call"], params, derived=lazy)

    return await compose(descriptor)


def _check_rate_tolerance(tolerance: float, *, can_disable: bool = True) -> None:
    if not evaluate_policy("financial.intent.rate_valid", {"rate": str(tolerance)}):
        raise BittensorError(
            f"rate_tolerance must be a fraction in [0, 1), got {tolerance!r} (0.05 = 5%)."
            + (
                " To trade with no price bound, disable slippage protection "
                "(slippage_protection=False / --no-slippage-protection) instead."
                if can_disable
                else ""
            )
        )


async def _swap_quote_facts(
    substrate,
    *,
    netuid: int,
    tao_in: Optional[Balance] = None,
    alpha_in: Optional[Balance] = None,
) -> list[tuple[str, str]]:
    """Simulated swap outcome as review facts: what you receive, at what rate.

    One direction per call: ``tao_in`` quotes staking (TAO → alpha),
    ``alpha_in`` quotes unstaking (alpha → TAO). Best-effort — a preview
    must never block the transaction, so any simulation failure yields no
    facts rather than an error.
    """
    try:
        if tao_in is not None:
            r = await substrate.runtime_call(
                *SwapRuntimeApi.sim_swap_tao_for_alpha, {"netuid": netuid, "tao": tao_in.rao}
            )
            received = Balance.from_rao(int(r["alpha_amount"]), netuid)
            paid_rao, received_rao = tao_in.rao, received.rao
        else:
            r = await substrate.runtime_call(
                *SwapRuntimeApi.sim_swap_alpha_for_tao, {"netuid": netuid, "alpha": alpha_in.rao}
            )
            received = Balance.from_rao(int(r["tao_amount"]))
            paid_rao, received_rao = alpha_in.rao, received.rao
    except Exception:
        return []
    if received.rao <= 0:
        return []
    rate = (paid_rao if tao_in is not None else received_rao) / (
        received_rao if tao_in is not None else paid_rao
    )
    facts = [("receive", f"~{received}"), ("rate", f"{rate:,.4f} τ/α")]
    tao_fee = int(r.get("tao_fee") or 0)
    alpha_fee = int(r.get("alpha_fee") or 0)
    if tao_fee:
        facts.append(("swap fee", f"~{Balance.from_rao(tao_fee)}"))
    elif alpha_fee:
        facts.append(("swap fee", f"~{Balance.from_rao(alpha_fee, netuid)}"))
    tao_slip = int(r.get("tao_slippage") or 0)
    alpha_slip = int(r.get("alpha_slippage") or 0)
    if tao_slip:
        facts.append(("slippage", f"~{Balance.from_rao(tao_slip)} price impact"))
    elif alpha_slip:
        facts.append(("slippage", f"~{Balance.from_rao(alpha_slip, netuid)} price impact"))
    return facts


async def _alpha_price_rao(substrate, netuid: int) -> int:
    """Current spot alpha price (rao per alpha) used to derive a limit price."""
    price = await substrate.runtime_call(*SwapRuntimeApi.current_alpha_price, [netuid])
    if price is None:
        raise BittensorError(
            f"could not read the alpha price for netuid {netuid} to derive a slippage "
            "limit; retry, or disable slippage protection to submit without a bound"
        )
    return int(price)


async def _swap_limit_price_rao(
    substrate, origin_netuid: int, dest_netuid: int, rate_tolerance: float
) -> int:
    """Fill-or-kill origin/destination price-ratio limit (scaled by 1e9)."""
    origin_price = await _alpha_price_rao(substrate, origin_netuid)
    dest_price = await _alpha_price_rao(substrate, dest_netuid)
    if dest_price <= 0:
        raise BittensorError(
            f"netuid {dest_netuid} has no alpha price; cannot derive a "
            "slippage limit — disable slippage protection to submit anyway"
        )
    # The chain compares the limit against the origin/destination price
    # ratio (falling as the swap executes), scaled by 1e9.
    from .._policy import evaluate_policy

    return int(
        evaluate_policy(
            "financial.intent.ratio_limit",
            {"left": origin_price, "right": dest_price, "rate": rate_tolerance},
        )
    )


async def _stake_price_limit_rao(substrate, netuid, rate, buy):
    return int(
        evaluate_policy(
            "financial.intent.price_limit",
            {
                "price": await _alpha_price_rao(substrate, netuid),
                "rate": str(rate),
                "buy": buy,
            },
        )
    )


async def _compose_swap_stake(
    substrate, *, hotkey, origin_netuid, dest_netuid, rao, slippage_protection, rate_tolerance
):
    return await _compose_policy_staking(
        substrate,
        "swap_stake",
        {
            "origin_netuid": origin_netuid,
            "dest_netuid": dest_netuid,
            "slippage_protection": slippage_protection,
        },
        hotkey=hotkey,
        amount=rao,
        derived={
            "limit_price": partial(
                _swap_limit_price_rao, substrate, origin_netuid, dest_netuid, rate_tolerance
            )
        },
    )


# Same-subnet ``move_stake`` credits the dest hotkey through share-pool math
# that can floor the readable position by 1 rao (issue #3081). A following
# ``swap_stake`` of the exact moved amount then fails ``NotEnoughStakeToWithdraw``.
# Batch encoding cannot see the post-move balance, so the swap targets one rao
# less and leaves that dust on the dest hotkey at the origin subnet.
_SHARE_POOL_DUST_WARNING = (
    "same-subnet move can floor the dest position by 1 rao; the following swap "
    "uses amount-1 so the batch does not fail, and 1 rao stays on the dest "
    "hotkey at the origin subnet"
)


def _executable_after_same_subnet_move(rao: int) -> int:
    try:
        return int(
            evaluate_policy("financial.staking_amount", {"kind": "move_swap", "amount": rao})
        )
    except (ValueError, TypeError):
        raise BittensorError(
            f"cannot move-then-swap {rao} rao: same-subnet move_stake can lose "
            "1 rao to share-pool rounding, leaving nothing to swap. Move a "
            "larger amount, or change only the hotkey or only the subnet"
        ) from None


async def _compose_move_then_swap(
    substrate,
    *,
    origin_hotkey,
    dest_hotkey,
    origin_netuid,
    dest_netuid,
    rao,
    slippage_protection,
    rate_tolerance,
):
    _executable_after_same_subnet_move(rao)
    return await _compose_policy_staking(
        substrate,
        "move_swap_stake",
        {
            "origin_netuid": origin_netuid,
            "dest_netuid": dest_netuid,
            "dest_hotkey_ss58": dest_hotkey,
            "slippage_protection": slippage_protection,
        },
        origin_hotkey=origin_hotkey,
        amount=rao,
        derived={
            "limit_price": partial(
                _swap_limit_price_rao, substrate, origin_netuid, dest_netuid, rate_tolerance
            )
        },
    )


# Reserved on top of the existential deposit when staking ``all``, so the
# transaction fee never makes the build unaffordable (typical fees are ~τ0.000125).
_ALL_STAKE_FEE_HEADROOM_RAO = 500_000  # τ0.0005


async def _stakeable_rao(substrate, wallet: Any, function=None) -> int:
    """The coldkey's free balance minus the existential deposit and a fee headroom.

    Resolves an ``amount = "all"`` for ``add_stake`` at build time; refuses to
    build when the remainder is nothing.
    """
    approved = (
        await approved_staking_amount(function, "amount_staked") if function is not None else None
    )
    if approved is not None:
        return approved
    coldkey = public_view(wallet, "coldkey").ss58_address
    account = await substrate.query(*st.System.Account, [coldkey])
    free = int(((account or {}).get("data") or {}).get("free") or 0)
    deposit = int(await substrate.constant(*constants.Balances.ExistentialDeposit))
    from .._policy import evaluate_policy

    try:
        return int(
            evaluate_policy(
                "financial.intent.free_amount",
                {
                    "free": free,
                    "existential_deposit": deposit,
                    "headroom": _ALL_STAKE_FEE_HEADROOM_RAO,
                },
            )
        )
    except ValueError as error:
        raise BittensorError(
            f"nothing to stake: free balance {Balance.from_rao(free)} does not cover "
            "the existential deposit plus the transaction fee"
        ) from error


async def _staked_rao(
    substrate,
    wallet: Any,
    hotkey_ss58: str,
    netuid: int,
    *,
    action: str = "unstake",
    allow_empty: bool = False,
    pinned_function: Optional[str] = None,
) -> int:
    """Current stake (rao) the signing coldkey holds on ``hotkey_ss58`` at ``netuid``.

    Resolves an ``amount = "all"`` at build time; refuses to build a no-op when
    there is nothing staked, unless ``allow_empty`` (a following claim will
    create the position).
    """
    if pinned_function is not None:
        approved = await approved_staking_amount(pinned_function, "alpha_amount")
        if approved is not None:
            return approved
    coldkey = public_view(wallet, "coldkey").ss58_address
    info = await substrate.runtime_call(
        *StakeInfoRuntimeApi.get_stake_info_for_hotkey_coldkey_netuid,
        [hotkey_ss58, coldkey, netuid],
    )
    rao = 0 if info is None else int(info["stake"])
    try:
        return int(
            evaluate_policy(
                "financial.staking_amount",
                {"kind": "stake", "amount": rao, "allow_empty": allow_empty},
            )
        )
    except (ValueError, TypeError):
        raise BittensorError(
            f"nothing to {action}: no stake on {hotkey_ss58} at netuid {netuid}"
        ) from None


async def _resolve_unstake_amount(
    substrate,
    wallet: Any,
    *,
    hotkey_ss58: str,
    netuid: int,
    amount_alpha: Money,
    claim: bool,
    function="remove_stake_limit",
) -> tuple[int, bool]:
    """Resolve ``all`` and identify the atomic root claim-all special case."""
    decision = _staking_route(
        "remove_stake",
        {
            "claim": claim,
            "netuid": netuid,
            "amount_alpha": "all" if amount_alpha == ALL else amount_alpha.rao,
        },
    )
    claim_all = decision["claim_all"]
    if amount_alpha != ALL:
        return cast(Balance, amount_alpha).rao, claim_all

    approved = await approved_staking_amount(
        "remove_stake" if claim_all else function, "amount_unstaked"
    )
    if approved is not None:
        return approved, claim_all

    # Preserve the no-op guard, then let plain remove_stake cap u64::MAX to
    # the post-claim balance so the just-claimed yield is included atomically.
    current_rao = await _staked_rao(substrate, wallet, hotkey_ss58, netuid)
    return (int(decision["amount"]) if claim_all else current_rao), claim_all


async def _resolve_move_amount(
    substrate,
    wallet: Any,
    *,
    origin_hotkey_ss58: str,
    origin_netuid: int,
    amount_alpha: Money,
    claim: bool,
    function="move_stake",
) -> tuple[int, bool]:
    """Resolve the move amount and whether a root claim must precede it.

    ``claim=True`` always precedes the move on root. A pre-execution
    ``get_basket_payout`` quote is not the post-claim balance: the claim
    first flushes pending basket deposits, then pays what is owed. For
    ``all``, pass ``u64::MAX`` so the runtime caps to the live origin
    position after that claim.
    """
    if evaluate_policy("financial.staking_claim", {"claim": claim, "netuid": origin_netuid}).get(
        "error"
    ):
        raise BittensorError(
            "claim=True is only valid when moving from root (netuid 0). "
            "claim_root_with_hotkey pays this validator's whole basket "
            "entitlement, not a proportional slice of the move."
        )
    decision = _staking_route(
        "move_stake",
        {
            "claim": claim,
            "origin_netuid": origin_netuid,
            "amount_alpha": "all" if amount_alpha == ALL else amount_alpha.rao,
        },
    )
    will_claim = decision["claim"]
    if amount_alpha != ALL:
        return cast(Balance, amount_alpha).rao, will_claim
    if will_claim:
        return int(decision["amount"]), True
    approved = await approved_staking_amount(function, "alpha_amount")
    if approved is not None:
        return approved, False
    current_rao = await _staked_rao(
        substrate,
        wallet,
        origin_hotkey_ss58,
        origin_netuid,
        action="move",
    )
    return current_rao, False


async def _lockable_rao(substrate, coldkey_ss58: str, netuid: int) -> int:
    """Unlocked stake (rao) a coldkey can still lock on ``netuid``.

    Resolves ``amount = "all"`` for ``lock_stake``; refuses to build when
    nothing is unlocked.
    """
    _total, _locked, available = await _availability_rao(substrate, coldkey_ss58, netuid)
    try:
        return int(
            evaluate_policy("financial.staking_amount", {"kind": "lock", "amount": available})
        )
    except (ValueError, TypeError):
        raise BittensorError(f"nothing to lock: no unlocked stake on netuid {netuid}") from None


async def _lock_hotkey(substrate, coldkey_ss58: str, netuid: int) -> Optional[str]:
    """Hotkey a coldkey's conviction lock targets on ``netuid``, or None."""
    rows = await substrate.query_map(*st.SubtensorModule.Lock, [coldkey_ss58])
    for key, _value in rows:
        # Key shape is (netuid, hotkey) when the map is scoped to the coldkey.
        if isinstance(key, (list, tuple)) and len(key) >= 2 and int(key[0]) == netuid:
            return str(key[1])
    return None


async def _availability_rao(substrate, coldkey_ss58: str, netuid: int) -> tuple[int, int, int]:
    """``(total, locked, available)`` rao for a coldkey on one subnet."""
    raw = await substrate.runtime_call(
        *StakeInfoRuntimeApi.get_stake_availability_for_coldkeys,
        [[coldkey_ss58], [netuid]],
    )
    entry = ((raw or {}).get(coldkey_ss58) or {}).get(netuid) or {}
    if not entry:
        entry = ((raw or {}).get(coldkey_ss58) or {}).get(str(netuid)) or {}
    return (
        int(entry.get("total") or 0),
        int(entry.get("locked") or 0),
        int(entry.get("available") or 0),
    )


CLAIM_HELP = (
    "Also redeem this validator's whole basket entitlement before unstaking, "
    "in one atomic batch. Root only (netuid 0). This is not a proportional "
    "payout: unstaking 40% still claims 100% of the basket. The chain has no "
    "proportional-claim call. Claimed yield is restaked on root, then the "
    "unstake runs — pass `all` to take principal and yield out together. "
    "Unavailable while RootStakeUnlockInterval is nonzero, because the claim "
    "starts a new hold window; claim first, wait, then unstake in that mode."
)

CLAIM_NOT_PROPORTIONAL = (
    "claims the entire basket entitlement for this validator (not a "
    "proportional slice of the unstake), then unstakes principal"
)

MOVE_CLAIM_HELP = (
    "Also redeem this validator's whole basket entitlement before moving, "
    "in one atomic batch. Root only (netuid 0). This is not a proportional "
    "payout: moving 40% still claims 100% of the basket. The chain has no "
    "proportional-claim call. Claimed yield is restaked on the origin, then "
    "the move runs — pass `all` to take principal and yield together. "
    "Unavailable while RootStakeUnlockInterval is nonzero, because the claim "
    "starts a new hold window; claim first, wait, then move in that mode."
)

CLAIM_THEN_MOVE_NOT_PROPORTIONAL = (
    "claims the entire basket entitlement for this validator (not a "
    "proportional slice of the move), then moves principal"
)


async def _root_claimable_rao(substrate, coldkey_ss58: str, hotkey_ss58: str) -> Optional[int]:
    """Realizable TAO (rao) this coldkey would get from ``claim_root_with_hotkey``.

    ``None`` if the payout read failed. Best-effort: callers must not block
    the plan or the unstake on a failed read.
    """
    try:
        payout = await substrate.runtime_call(
            *BetaBasketRuntimeApi.get_basket_payout,
            [hotkey_ss58, coldkey_ss58],
        )
    except Exception:
        return None
    return int(payout or 0)


async def _root_claimable_warning(substrate, coldkey_ss58: str, hotkey_ss58: str) -> Optional[str]:
    """Warn when unstaking root would leave basket yield unclaimed.

    Root ``remove_stake`` / ``unstake_all`` move principal only; accrued basket
    entitlement stays owed until ``btcli root claim`` or ``--claim``.
    """
    rao = await _root_claimable_rao(substrate, coldkey_ss58, hotkey_ss58)
    if rao is None or rao <= 0:
        return None
    return (
        f"{Balance.from_rao(rao)} remains claimable via `btcli root claim` "
        "or `--claim` (whole entitlement, not a slice of this unstake)"
    )


def _as_call(built):
    """Unwrap a :class:`BuiltCall` so it can sit inside ``Utility.batch_all``."""
    return built.call if isinstance(built, BuiltCall) else built


async def _compose_unstake_with_optional_claim(
    substrate,
    follow_up_call,
    *,
    claim: bool,
    hotkey_ss58: str,
    netuid: Optional[int],
):
    """Optionally wrap ``claim_root_with_hotkey`` then the follow-up in ``batch_all``.

    ``netuid`` is ``None`` for ``unstake_all`` (root is always included). A
    non-root ``--claim`` is refused: there is no basket on other subnets.
    Used by unstake and by same-coldkey ``move_stake``.
    """
    decision = evaluate_policy("financial.staking_claim", {"claim": claim, "netuid": netuid})
    if not decision.get("claim") and not decision.get("error"):
        return follow_up_call
    if decision.get("error") == "non_root":
        raise BittensorError(
            "claim=True is only valid when the origin is root (netuid 0). "
            "claim_root_with_hotkey pays this validator's whole basket "
            "entitlement, not a proportional slice of the follow-up."
        )
    interval = int(await substrate.query(*st.SubtensorModule.RootStakeUnlockInterval) or 0)
    if (
        evaluate_policy(
            "financial.staking_claim", {"claim": claim, "netuid": netuid, "interval": interval}
        ).get("error")
        == "hold"
    ):
        raise BittensorError(
            "claim then move/unstake cannot execute atomically while "
            f"RootStakeUnlockInterval is {interval} blocks: a successful claim "
            "refreshes the root-stake hold before the follow-up runs. Claim "
            "first, wait for the hold interval, then move or unstake."
        )
    claim_call = await substrate.compose(
        calls.SubtensorModule.claim_root_with_hotkey(hotkey=hotkey_ss58)
    )
    return await substrate.compose(
        calls.Utility.batch_all(calls=[claim_call, _as_call(follow_up_call)])
    )


class _OptionalRootClaimIntent(Intent):
    """Preflight the embedded claim in claim-then-unstake / claim-then-move intents."""

    claim: bool

    def claim_hotkey(self) -> str:
        return self.hotkey_ss58

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        base = await super().preflight(
            substrate,
            dispatch_origin,
            fee_payer,
            call=call,
        )
        if not self.claim:
            return base
        netuid = getattr(self, "netuid", None)
        if netuid is None:
            netuid = getattr(self, "origin_netuid", None)
        if netuid is not None and int(netuid) != 0:
            return base  # build() reports the invalid non-root combination

        from .registration import ClaimRootWithHotkey

        claim = ClaimRootWithHotkey(hotkey_ss58=self.claim_hotkey())
        claim_preview = await claim.preflight(
            substrate,
            dispatch_origin,
            fee_payer,
            call=call,
        )
        return IntentPreflight(
            effects=[*base.effects, *claim_preview.effects],
            warnings=[*base.warnings, *claim_preview.warnings],
            blocks=[*base.blocks, *claim_preview.blocks],
            required_free=claim_preview.required_free,
            available_free=claim_preview.available_free,
            estimated_fee=claim_preview.estimated_fee,
            facts=[*base.facts, *claim_preview.facts],
        )


@register
@dataclass
class AddStake(Intent):
    """Stake TAO from the coldkey onto a hotkey.

    Swaps TAO from the coldkey's free balance into the subnet's alpha at the
    current pool price and credits the result to your stake on the hotkey; on
    netuid 0 (root) the stake stays TAO-denominated. The swap moves the pool,
    so large amounts incur slippage. By default the call is slippage-protected:
    it fails (``SlippageTooHigh``) instead of filling once the price rises more
    than ``rate_tolerance`` (5%) above the price at submission — raise the
    tolerance or set ``slippage_protection`` to False to execute at any price,
    or use ``add_stake_limit`` to set an explicit limit price. The position's
    value then follows the pool price and the validator's performance, and can
    be exited later with ``remove_stake``. Pass ``all`` to stake the whole free
    balance minus the existential deposit and a small fee headroom. Fails if
    the coldkey's free balance cannot cover the amount plus the transaction
    fee, and with ``AmountTooLow`` when the amount is below the chain minimum
    of 0.002 TAO plus the swap fee. Dynamic subnets also reject a single swap
    larger than 1000x the pool's TAO reserve (``InsufficientLiquidity``).
    """

    op = "add_stake"
    signer = "coldkey"
    wraps = (("SubtensorModule", "add_stake"), ("SubtensorModule", "add_stake_limit"))
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_tao",)

    hotkey_ss58: str = field(
        metadata={"help": "Hotkey the stake is added to (the validator you are backing)."}
    )
    netuid: int = field(metadata={"help": NETUID_HELP})
    amount_tao: Money = field(
        metadata={
            "help": "How much of the coldkey's free balance to stake, or `all` "
            "(everything minus the existential deposit and fee headroom)."
        }
    )
    slippage_protection: bool = field(default=True, metadata={"help": SLIPPAGE_PROTECTION_HELP})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        self.amount_tao = call_amount(
            self.amount_tao, self.wraps[0], "amount_staked", netuid=self.netuid, allow_all=True
        )
        _check_rate_tolerance(self.rate_tolerance)

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args)
        rao = (
            await _stakeable_rao(substrate, wallet, route["function"])
            if self.amount_tao == ALL
            else self.amount_tao.rao
        )
        derived = None
        if route["needs_limit"] and not route["explicit_limit"]:
            derived = {
                "limit_price": partial(
                    _stake_price_limit_rao, substrate, self.netuid, self.rate_tolerance, True
                )
            }
        return await _compose_policy_staking(
            substrate, self.op, args, hotkey=self.hotkey_ss58, amount=rao, derived=derived
        )

    def summary(self) -> str:
        amount = "ALL free TAO" if self.amount_tao == ALL else str(self.amount_tao)
        note = (
            f" (fails if price moves >{self.rate_tolerance:.2%})"
            if self.slippage_protection
            else " (no slippage protection)"
        )
        return f"stake {amount} to {self.hotkey_ss58} on netuid {self.netuid}{note}"

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        # What the TAO buys at the current pool price. Root stake (netuid 0)
        # stays TAO-denominated, and ``all`` only resolves at build time —
        # no quote for either.
        if self.netuid != 0 and self.amount_tao != ALL:
            facts = await _swap_quote_facts(substrate, netuid=self.netuid, tao_in=self.amount_tao)
            if facts:
                preview.facts = [*facts, *preview.facts]
                preview.facts_title = "Quote"
        return preview

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.amount_tao == ALL:
            return [
                "stakes the entire free balance (minus the existential deposit and fee headroom)"
            ]
        return []

    def spend(self):
        from ._shared import spend

        return spend(self)


@register
@dataclass
class RemoveStake(_OptionalRootClaimIntent):
    """Unstake alpha from a hotkey back to the coldkey.

    Swaps the alpha position back to TAO at the current pool price and credits
    it to the signing coldkey's free balance. Pass ``all`` to exit the entire
    position on that hotkey and subnet (the build fails if nothing is staked
    there). Like staking, the swap moves the pool, so large amounts incur
    slippage. By default the call is slippage-protected: it fails
    (``SlippageTooHigh``) instead of filling once the price falls more than
    ``rate_tolerance`` (5%) below the price at submission — raise the tolerance
    or set ``slippage_protection`` to False to execute at any price, or use
    ``remove_stake_limit`` to set an explicit limit price. The hotkey and
    netuid must match where the stake is actually held, and the subnet must
    have subtoken trading enabled. The requested amount is capped to the
    stake currently available. A partial unstake must leave a remainder
    worth at least 0.002 TAO at the simulated pool price — exit the full
    position instead of leaving dust (``AmountTooLow``).

    On root (netuid 0), unstake returns principal only. Accrued basket yield
    stays owed until ``claim_root_with_hotkey``. Pass ``claim=True`` to redeem
    this validator's whole entitlement first, then unstake, in one batch.
    That is not a proportional payout: the claim pays 100% of the basket,
    not a slice of the amount you unstake.
    """

    op = "remove_stake"
    signer = "coldkey"
    wraps = (
        ("SubtensorModule", "remove_stake"),
        ("SubtensorModule", "remove_stake_limit"),
        ("SubtensorModule", "claim_root_with_hotkey"),
        ("Utility", "batch_all"),
    )
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    hotkey_ss58: str = field(metadata={"help": STAKE_HOTKEY_HELP})
    netuid: int = field(metadata={"help": NETUID_HELP})
    amount_alpha: Money = field(
        metadata={"help": "How much to unstake from this position, or ``all``."}
    )
    slippage_protection: bool = field(default=True, metadata={"help": SLIPPAGE_PROTECTION_HELP})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )
    claim: bool = field(default=False, metadata={"help": CLAIM_HELP})

    def __post_init__(self):
        self.amount_alpha = call_amount(
            self.amount_alpha, self.wraps[0], "amount_unstaked", netuid=self.netuid, allow_all=True
        )
        _check_rate_tolerance(self.rate_tolerance)

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args)
        rao, _claim_all = await _resolve_unstake_amount(
            substrate,
            wallet,
            hotkey_ss58=self.hotkey_ss58,
            netuid=self.netuid,
            amount_alpha=self.amount_alpha,
            claim=self.claim,
            function=route["function"],
        )
        derived = None
        if route["needs_limit"] and not route["explicit_limit"]:
            derived = {
                "limit_price": partial(
                    _stake_price_limit_rao, substrate, self.netuid, self.rate_tolerance, False
                )
            }
        unstake = await _compose_policy_staking(
            substrate, self.op, args, hotkey=self.hotkey_ss58, amount=rao, derived=derived
        )
        return await _compose_unstake_with_optional_claim(
            substrate, unstake, claim=self.claim, hotkey_ss58=self.hotkey_ss58, netuid=self.netuid
        )

    def summary(self) -> str:
        amount = "ALL alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        note = (
            f" (fails if price moves >{self.rate_tolerance:.2%})"
            if self.slippage_protection
            else " (no slippage protection)"
        )
        prefix = "claim basket yield then " if self.claim else ""
        return f"{prefix}unstake {amount} from {self.hotkey_ss58} on netuid {self.netuid}{note}"

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        # What the alpha sells for at the current pool price. Root unstake
        # (netuid 0) is TAO already, and ``all`` only resolves at build time.
        if self.netuid != 0 and self.amount_alpha != ALL:
            facts = await _swap_quote_facts(
                substrate, netuid=self.netuid, alpha_in=self.amount_alpha
            )
            if facts:
                preview.facts = [*facts, *preview.facts]
                preview.facts_title = "Quote"
        return preview

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out: list[str] = []
        if self.amount_alpha == ALL:
            out.append("removes the entire stake from this hotkey on this subnet")
        if self.netuid == 0 and self.claim:
            out.append(CLAIM_NOT_PROPORTIONAL)
        elif self.netuid == 0:
            claimable = await _root_claimable_warning(substrate, signer_address, self.hotkey_ss58)
            if claimable:
                out.append(claimable)
        return out


@register
@dataclass
class MoveStake(_OptionalRootClaimIntent):
    """Move alpha between hotkeys and/or subnets.

    Re-delegates an existing position without passing through the coldkey's
    free balance: the stake leaves the origin hotkey on the origin subnet and
    lands on the destination hotkey at the destination subnet. Moving within
    one subnet just changes which validator backs the stake. Moving across
    subnets swaps through both pools and can incur slippage on each leg.

    Cross-subnet moves are slippage-protected by default: they compose
    ``move_stake_limit`` with a fill-or-kill price ratio. Same-subnet moves
    stay a single ``move_stake``. Disable ``slippage_protection`` to submit
    the bare cross-subnet ``move_stake`` at any price.

    Ownership stays with the signing coldkey — use ``transfer_stake`` to hand
    the position to another coldkey, or ``swap_stake`` when only the subnet
    changes. Pass ``all`` to move the entire origin position.

    On root (netuid 0), a move takes principal only. Accrued basket yield
    stays owed on the origin until ``claim_root_with_hotkey``. Pass
    ``claim=True`` to redeem this validator's whole entitlement first, then
    move, in one batch. That is not a proportional payout: the claim pays
    100% of the basket, not a slice of the amount you move. Pass ``all``
    with ``claim=True`` to move the live origin position after the claim:
    the follow-up uses ``u64::MAX``, which the runtime caps to whatever
    root stake exists once the claim has flushed pending basket deposits
    and restaked the payout.
    """

    op = "move_stake"
    signer = "coldkey"
    wraps = (
        ("SubtensorModule", "move_stake"),
        ("SubtensorModule", "move_stake_limit"),
        ("SubtensorModule", "claim_root_with_hotkey"),
        ("Utility", "batch_all"),
    )
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    origin_hotkey_ss58: str = field(metadata={"help": "Hotkey the stake moves away from."})
    origin_netuid: int = field(metadata={"help": ORIGIN_NETUID_HELP})
    dest_hotkey_ss58: str = field(metadata={"help": "Hotkey the stake moves to."})
    dest_netuid: int = field(metadata={"help": DEST_NETUID_HELP})
    amount_alpha: Money = field(
        metadata={"help": "How much of the origin position to move, or ``all``."}
    )
    slippage_protection: bool = field(default=True, metadata={"help": SLIPPAGE_PROTECTION_HELP})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )
    claim: bool = field(default=False, metadata={"help": MOVE_CLAIM_HELP})

    def __post_init__(self):
        self.amount_alpha = call_amount(
            self.amount_alpha,
            self.wraps[0],
            "alpha_amount",
            netuid=self.origin_netuid,
            allow_all=True,
        )
        _check_rate_tolerance(self.rate_tolerance)

    def claim_hotkey(self) -> str:
        return self.origin_hotkey_ss58

    def _changes_subnet(self) -> bool:
        return self.origin_netuid != self.dest_netuid

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args, origin_hotkey=self.origin_hotkey_ss58)
        rao, will_claim = await _resolve_move_amount(
            substrate,
            wallet,
            origin_hotkey_ss58=self.origin_hotkey_ss58,
            origin_netuid=self.origin_netuid,
            amount_alpha=self.amount_alpha,
            claim=self.claim,
            function=route["function"],
        )
        move = await _compose_policy_staking(
            substrate,
            self.op,
            args,
            origin_hotkey=self.origin_hotkey_ss58,
            amount=rao,
            derived={
                "limit_price": partial(
                    _swap_limit_price_rao,
                    substrate,
                    self.origin_netuid,
                    self.dest_netuid,
                    self.rate_tolerance,
                )
            },
        )
        return await _compose_unstake_with_optional_claim(
            substrate,
            move,
            claim=will_claim,
            hotkey_ss58=self.origin_hotkey_ss58,
            netuid=self.origin_netuid,
        )

    def summary(self) -> str:
        amount = "ALL alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        note = ""
        if self._changes_subnet():
            note = (
                f" (fails if price ratio moves >{self.rate_tolerance:.2%})"
                if self.slippage_protection
                else " (no slippage protection)"
            )
        prefix = "claim basket yield then " if self.claim else ""
        return (
            f"{prefix}move {amount} from {self.origin_hotkey_ss58} "
            f"on netuid {self.origin_netuid} to {self.dest_hotkey_ss58} "
            f"on netuid {self.dest_netuid}{note}"
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out: list[str] = []
        if self.amount_alpha == ALL:
            out.append("moves the entire origin position")
        if self.origin_netuid == 0 and self.claim:
            out.append(CLAIM_THEN_MOVE_NOT_PROPORTIONAL)
        elif self.origin_netuid == 0:
            claimable = await _root_claimable_warning(
                substrate, signer_address, self.origin_hotkey_ss58
            )
            if claimable:
                out.append(claimable)
        return out

    def touches_netuids(self) -> list[int]:
        return [self.origin_netuid, self.dest_netuid]


@register
@dataclass
class AddStakeLimit(Intent):
    """Stake TAO with a limit price (slippage protection).

    Same as ``add_stake`` except the TAO-to-alpha swap only executes while the
    pool price stays within the limit. With ``allow_partial`` the call stakes
    as much as fits under the limit and leaves the rest in the free balance;
    without it the whole call fails once the limit would be breached. Like
    ``add_stake``, the amount must be at least the chain minimum of 0.002 TAO
    plus the swap fee (``AmountTooLow``). Prefer this over plain ``add_stake``
    for large amounts or thin pools, where the swap itself moves the price.
    Pass ``all`` to stake the whole free balance minus the existential
    deposit and a small fee headroom.
    """

    op = "add_stake_limit"
    signer = "coldkey"
    wraps = (("SubtensorModule", "add_stake_limit"),)
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_tao",)

    hotkey_ss58: str = field(
        metadata={"help": "Hotkey the stake is added to (the validator you are backing)."}
    )
    netuid: int = field(metadata={"help": NETUID_HELP})
    amount_tao: Money = field(
        metadata={
            "help": "How much of the coldkey's free balance to stake, or `all` "
            "(everything minus the existential deposit and fee headroom)."
        }
    )
    limit_price_rao: int = field(metadata={"help": LIMIT_PRICE_HELP})
    allow_partial: bool = field(default=False, metadata={"help": ALLOW_PARTIAL_HELP})

    def __post_init__(self):
        self.amount_tao = call_amount(
            self.amount_tao, self.wraps[0], "amount_staked", netuid=self.netuid, allow_all=True
        )

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args)
        rao = (
            await _stakeable_rao(substrate, wallet, route["function"])
            if self.amount_tao == ALL
            else self.amount_tao.rao
        )
        derived = None
        if route["needs_limit"] and not route["explicit_limit"]:
            derived = {
                "limit_price": partial(
                    _stake_price_limit_rao, substrate, self.netuid, self.rate_tolerance, True
                )
            }
        return await _compose_policy_staking(
            substrate, self.op, args, hotkey=self.hotkey_ss58, amount=rao, derived=derived
        )

    def summary(self) -> str:
        amount = "ALL free TAO" if self.amount_tao == ALL else str(self.amount_tao)
        return (
            f"stake {amount} to {self.hotkey_ss58} on netuid {self.netuid} "
            f"(limit {self.limit_price_rao} rao/alpha)"
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.amount_tao == ALL:
            return [
                "stakes the entire free balance (minus the existential deposit and fee headroom)"
            ]
        return []

    def spend(self):
        from ._shared import spend

        return spend(self)


@register
@dataclass
class RemoveStakeLimit(_OptionalRootClaimIntent):
    """Unstake alpha with a limit price (slippage protection).

    Same as ``remove_stake`` except the alpha-to-TAO swap only executes while
    the pool price stays within the limit. With ``allow_partial`` it unstakes
    what it can within the limit and leaves the rest staked; without it the
    whole call fails once the limit would be breached. Pass ``all`` to target
    the entire position (the build fails if nothing is staked there). Like
    ``remove_stake``, a partial unstake must leave a remainder worth at
    least 0.002 TAO at the simulated pool price (``AmountTooLow``). Prefer
    this over plain ``remove_stake`` when exiting large positions.

    On root (netuid 0), pass ``claim=True`` to redeem this validator's whole
    basket entitlement first, then unstake. That is not a proportional
    payout: the claim pays 100% of the basket.
    """

    op = "remove_stake_limit"
    signer = "coldkey"
    wraps = (
        ("SubtensorModule", "remove_stake_limit"),
        ("SubtensorModule", "remove_stake"),
        ("SubtensorModule", "claim_root_with_hotkey"),
        ("Utility", "batch_all"),
    )
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    hotkey_ss58: str = field(metadata={"help": STAKE_HOTKEY_HELP})
    netuid: int = field(metadata={"help": NETUID_HELP})
    amount_alpha: Money = field(
        metadata={"help": "How much to unstake from this position, or ``all``."}
    )
    limit_price_rao: int = field(metadata={"help": LIMIT_PRICE_HELP})
    allow_partial: bool = field(default=False, metadata={"help": ALLOW_PARTIAL_HELP})
    claim: bool = field(default=False, metadata={"help": CLAIM_HELP})

    def __post_init__(self):
        self.amount_alpha = call_amount(
            self.amount_alpha, self.wraps[0], "amount_unstaked", netuid=self.netuid, allow_all=True
        )

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args)
        rao, _claim_all = await _resolve_unstake_amount(
            substrate,
            wallet,
            hotkey_ss58=self.hotkey_ss58,
            netuid=self.netuid,
            amount_alpha=self.amount_alpha,
            claim=self.claim,
            function=route["function"],
        )
        derived = None
        if route["needs_limit"] and not route["explicit_limit"]:
            derived = {
                "limit_price": partial(
                    _stake_price_limit_rao, substrate, self.netuid, self.rate_tolerance, False
                )
            }
        unstake = await _compose_policy_staking(
            substrate, self.op, args, hotkey=self.hotkey_ss58, amount=rao, derived=derived
        )
        return await _compose_unstake_with_optional_claim(
            substrate, unstake, claim=self.claim, hotkey_ss58=self.hotkey_ss58, netuid=self.netuid
        )

    def summary(self) -> str:
        amount = "ALL alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        prefix = "claim basket yield then " if self.claim else ""
        return (
            f"{prefix}unstake {amount} from {self.hotkey_ss58} on netuid "
            f"{self.netuid} (limit {self.limit_price_rao} rao/alpha)"
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out: list[str] = []
        if self.amount_alpha == ALL:
            out.append("removes the entire stake from this hotkey on this subnet")
        if self.netuid == 0 and self.claim:
            out.append(CLAIM_NOT_PROPORTIONAL)
        elif self.netuid == 0:
            claimable = await _root_claimable_warning(substrate, signer_address, self.hotkey_ss58)
            if claimable:
                out.append(claimable)
        return out


@register
@dataclass
class UnstakeAll(_OptionalRootClaimIntent):
    """Unstake everything from a hotkey across all subnets.

    Sweeps the signing coldkey's entire stake held on this hotkey across every
    subnet (root included) back to TAO in the coldkey's free balance. Subnets
    where subtoken trading is disabled or where the position fails validation
    are silently skipped, so the call can
    succeed while leaving some positions untouched. Alpha positions are sold
    at each pool's current price with no limit protection, so large positions
    can incur significant slippage. Use ``remove_stake`` to exit a single
    subnet, or ``unstake_all_alpha`` to consolidate onto root while staying
    staked.

    Pass ``claim=True`` to redeem this validator's whole root basket
    entitlement first, then unstake everything. That is not a proportional
    payout: the claim pays 100% of the basket.
    """

    op = "unstake_all"
    signer = "coldkey"
    wraps = (
        ("SubtensorModule", "unstake_all"),
        ("SubtensorModule", "claim_root_with_hotkey"),
        ("Utility", "batch_all"),
    )
    mev_shield_default = True

    hotkey_ss58: str = field(metadata={"help": "Hotkey whose entire stake is removed."})
    claim: bool = field(
        default=False,
        metadata={
            "help": (
                "Also redeem this validator's whole root basket entitlement "
                "before unstaking, in one atomic batch. This is not a "
                "proportional payout: the claim pays 100% of the basket. "
                "Claimed yield is restaked on root, then unstake-all takes "
                "principal and that yield out together. Unavailable while "
                "RootStakeUnlockInterval is nonzero; claim first, wait for the "
                "hold, then unstake in that mode."
            )
        },
    )

    async def build(self, substrate, wallet: Any):
        unstake = await substrate.compose(
            calls.SubtensorModule.unstake_all(hotkey=self.hotkey_ss58)
        )
        return await _compose_unstake_with_optional_claim(
            substrate,
            unstake,
            claim=self.claim,
            hotkey_ss58=self.hotkey_ss58,
            netuid=None,
        )

    def summary(self) -> str:
        prefix = "claim basket yield then " if self.claim else ""
        return f"{prefix}unstake ALL from {self.hotkey_ss58}"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out = ["removes the entire stake from this hotkey"]
        if self.claim:
            out.append(CLAIM_NOT_PROPORTIONAL)
        else:
            claimable = await _root_claimable_warning(substrate, signer_address, self.hotkey_ss58)
            if claimable:
                out.append(claimable)
        return out

    def affects_all_subnets(self) -> bool:
        from ._shared import metadata

        return metadata(self)["affects_all_subnets"]


@register
@dataclass
class UnstakeAllAlpha(Intent):
    """Unstake all alpha from a hotkey across subnets (moves it to root).

    Sells every alpha position the signing coldkey holds on this hotkey and
    restakes the proceeds as TAO on the root network (netuid 0), instead of
    releasing them to the free balance. Subnets where subtoken trading is
    disabled or where the position fails validation are silently skipped.
    Use it to consolidate onto root while keeping funds staked; use
    ``unstake_all`` to exit to free balance instead. Each pool swap happens
    at the current price with no limit protection, so large positions can
    incur slippage.
    """

    op = "unstake_all_alpha"
    signer = "coldkey"
    wraps = (("SubtensorModule", "unstake_all_alpha"),)
    mev_shield_default = True

    hotkey_ss58: str = field(metadata={"help": "Hotkey whose alpha stake is moved to root."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.SubtensorModule.unstake_all_alpha(hotkey=self.hotkey_ss58)
        )

    def summary(self) -> str:
        return f"unstake ALL alpha from {self.hotkey_ss58}"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return ["removes all alpha stake from this hotkey across every subnet"]

    def affects_all_subnets(self) -> bool:
        from ._shared import metadata

        return metadata(self)["affects_all_subnets"]


@register
@dataclass
class SwapStake(Intent):
    """Swap stake on one hotkey between two subnets.

    Moves part of a position from the origin subnet to the destination subnet
    while staying on the same hotkey: the alpha is swapped to TAO in the
    origin pool and then to alpha in the destination pool, so both legs can
    incur slippage. By default the call is slippage-protected: it fails
    (``SlippageTooHigh``) instead of filling once the origin/destination price
    ratio falls more than ``rate_tolerance`` (5%) below the ratio at submission
    — raise the tolerance or set ``slippage_protection`` to False to execute at
    any price. The two netuids must differ (``SameNetuid``). Use
    ``move_swap_stake`` (or ``move_stake``) when the hotkey should change too,
    and ``remove_stake`` plus ``add_stake`` only if you want to control each
    leg separately. Pass ``all`` to swap the entire origin position; on chain
    (spec 469+) ``alpha_amount = u64::MAX`` means the same, resolved against the
    live position at execution. A call that fails is charged the work it did,
    not its declared weight.
    """

    op = "swap_stake"
    signer = "coldkey"
    wraps = (("SubtensorModule", "swap_stake"), ("SubtensorModule", "swap_stake_limit"))
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    hotkey_ss58: str = field(metadata={"help": STAKE_HOTKEY_HELP})
    origin_netuid: int = field(metadata={"help": ORIGIN_NETUID_HELP})
    dest_netuid: int = field(metadata={"help": DEST_NETUID_HELP})
    amount_alpha: Money = field(
        metadata={"help": "How much of the origin position to swap across, or ``all``."}
    )
    slippage_protection: bool = field(default=True, metadata={"help": SLIPPAGE_PROTECTION_HELP})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        self.amount_alpha = call_amount(
            self.amount_alpha,
            self.wraps[0],
            "alpha_amount",
            netuid=self.origin_netuid,
            allow_all=True,
        )
        _check_rate_tolerance(self.rate_tolerance)

    async def build(self, substrate, wallet: Any):
        if self.amount_alpha == ALL:
            rao = await _staked_rao(
                substrate,
                wallet,
                self.hotkey_ss58,
                self.origin_netuid,
                action="swap",
                pinned_function="swap_stake_limit" if self.slippage_protection else "swap_stake",
            )
        else:
            rao = self.amount_alpha.rao
        return await _compose_swap_stake(
            substrate,
            hotkey=self.hotkey_ss58,
            origin_netuid=self.origin_netuid,
            dest_netuid=self.dest_netuid,
            rao=rao,
            slippage_protection=self.slippage_protection,
            rate_tolerance=self.rate_tolerance,
        )

    def summary(self) -> str:
        amount = "ALL alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        note = (
            f" (fails if price ratio moves >{self.rate_tolerance:.2%})"
            if self.slippage_protection
            else " (no slippage protection)"
        )
        return (
            f"swap {amount} on {self.hotkey_ss58} from netuid "
            f"{self.origin_netuid} to netuid {self.dest_netuid}{note}"
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.amount_alpha == ALL:
            return ["swaps the entire origin position"]
        return []

    def touches_netuids(self) -> list[int]:
        return [self.origin_netuid, self.dest_netuid]


@register
@dataclass
class MoveSwapStake(Intent):
    """Move stake to a new hotkey and swap it to a new subnet in one transaction.

    Same-subnet ``move_stake`` onto the destination hotkey, then
    ``swap_stake_limit`` to the destination subnet, wrapped in
    ``Utility.batch_all`` so both legs land or neither does. Prefer
    ``move_stake`` (which uses ``move_stake_limit``) for a single
    cross-subnet move. MEV shield is on by default. The two hotkeys and
    the two netuids must differ. Same-hotkey crosses are ``swap_stake``;
    same-subnet re-delegates are ``move_stake``.

    Share-pool rounding can make the post-move dest position readable as
    one rao less than the amount moved. The swap therefore uses ``amount - 1``
    so the batch does not fail with ``NotEnoughStakeToWithdraw``, and 1 rao
    stays on the dest hotkey at the origin subnet. A real one-call extrinsic
    still needs the chain (issue #3081). Pass ``all`` to take the entire
    origin position.
    """

    op = "move_swap_stake"
    signer = "coldkey"
    wraps = (
        ("SubtensorModule", "move_stake"),
        ("SubtensorModule", "swap_stake"),
        ("SubtensorModule", "swap_stake_limit"),
        ("Utility", "batch_all"),
    )
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    origin_hotkey_ss58: str = field(metadata={"help": "Hotkey the stake moves away from."})
    origin_netuid: int = field(metadata={"help": ORIGIN_NETUID_HELP})
    dest_hotkey_ss58: str = field(metadata={"help": "Hotkey the stake lands on."})
    dest_netuid: int = field(metadata={"help": DEST_NETUID_HELP})
    amount_alpha: Money = field(
        metadata={"help": "How much of the origin position to move and swap, or ``all``."}
    )
    slippage_protection: bool = field(default=True, metadata={"help": SLIPPAGE_PROTECTION_HELP})
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        if self.origin_hotkey_ss58 == self.dest_hotkey_ss58:
            raise BittensorError(
                "move_swap_stake needs a different dest hotkey; use swap_stake "
                "when only the subnet changes"
            )
        if self.origin_netuid == self.dest_netuid:
            raise BittensorError(
                "move_swap_stake needs a different dest subnet; use move_stake "
                "when only the hotkey changes"
            )
        self.amount_alpha = call_amount(
            self.amount_alpha,
            self.wraps[0],
            "alpha_amount",
            netuid=self.origin_netuid,
            allow_all=True,
        )
        _check_rate_tolerance(self.rate_tolerance)

    async def build(self, substrate, wallet: Any):
        if self.amount_alpha == ALL:
            rao = await _staked_rao(
                substrate,
                wallet,
                self.origin_hotkey_ss58,
                self.origin_netuid,
                action="move",
                pinned_function="move_stake",
            )
        else:
            rao = self.amount_alpha.rao
        return await _compose_move_then_swap(
            substrate,
            origin_hotkey=self.origin_hotkey_ss58,
            dest_hotkey=self.dest_hotkey_ss58,
            origin_netuid=self.origin_netuid,
            dest_netuid=self.dest_netuid,
            rao=rao,
            slippage_protection=self.slippage_protection,
            rate_tolerance=self.rate_tolerance,
        )

    def summary(self) -> str:
        amount = "ALL alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        note = (
            f" (fails if price ratio moves >{self.rate_tolerance:.2%})"
            if self.slippage_protection
            else " (no slippage protection)"
        )
        return (
            f"move {amount} from {self.origin_hotkey_ss58} to "
            f"{self.dest_hotkey_ss58} on netuid {self.origin_netuid}, then swap "
            f"to netuid {self.dest_netuid}{note}"
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out = [_SHARE_POOL_DUST_WARNING]
        if self.amount_alpha == ALL:
            out.append("moves the entire origin position")
        return out

    def touches_netuids(self) -> list[int]:
        return [self.origin_netuid, self.dest_netuid]


@register
@dataclass
class TransferStake(Intent):
    """Transfer stake ownership to another coldkey.

    Hands the position itself to the destination coldkey: after this call that
    coldkey — not you — controls and can unstake those funds, so this is a
    transfer of value and is irreversible. Double-check the destination
    address. The stake stays on the same hotkey by default; pass a destination
    hotkey to re-delegate it in the same call (dispatched as
    ``transfer_stake_and_hotkey``).

    Conviction locks: a lock is a coldkey-wide floor (stake hotkey and lock
    hotkey may differ). Amounts at or below free (unlocked) alpha transfer
    without moving the lock. Amounts above free pull locked mass with the
    stake — that locked portion must land on the **receiver's** existing lock
    hotkey or the call fails with ``LockHotkeyMismatch``. Fix: keep
    ``hotkey_ss58`` as the hotkey that holds the stake and set
    ``dest_hotkey_ss58`` to the receiver's lock hotkey (see ``btcli stake
    list`` / ``btcli conviction show``). Pulling from the lock hotkey when the stake
    still sits elsewhere fails with ``NotEnoughStakeToWithdraw``. See the
    conviction guide's "Transferring locked stake" section.

    It can also land on a different subnet, swapping through both pools (with
    slippage) when the netuids differ. Fails with ``TransferDisallowed`` when
    the subnet owner has disabled stake transfers on the origin or destination
    subnet. A spend-cap policy treats this as an unbounded spend and blocks it
    until the cap is raised. Use ``move_stake`` to re-delegate without changing
    owners. Pass ``all`` to hand over the entire origin position; on chain
    (spec 469+) ``alpha_amount = u64::MAX`` means the same and is resolved
    against the live position at execution, so a figure copied from a
    ``StakeAdded`` event — which can read one rao above the position — is not
    needed. A call that fails is charged the work it did, not its declared
    weight.
    """

    op = "transfer_stake"
    signer = "coldkey"
    wraps = (
        ("SubtensorModule", "transfer_stake"),
        ("SubtensorModule", "transfer_stake_and_hotkey"),
    )
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    dest_coldkey_ss58: str = field(
        metadata={"help": "Coldkey that becomes the new owner of the stake."}
    )
    hotkey_ss58: str = field(metadata={"help": STAKE_HOTKEY_HELP})
    origin_netuid: int = field(metadata={"help": ORIGIN_NETUID_HELP})
    dest_netuid: int = field(metadata={"help": DEST_NETUID_HELP})
    amount_alpha: Money = field(
        metadata={"help": "How much of the position to hand over, or ``all``."}
    )
    dest_hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={
            "help": "Hotkey the stake lands on. Defaults to the origin hotkey. "
            "Required when the transfer moves locked alpha and the receiver "
            "already locks to a different hotkey — pass their lock hotkey "
            "(see `btcli stake list` / `btcli conviction show`)."
        },
    )

    def __post_init__(self):
        self.amount_alpha = call_amount(
            self.amount_alpha,
            self.wraps[0],
            "alpha_amount",
            netuid=self.origin_netuid,
            allow_all=True,
        )

    def _changes_hotkey(self) -> bool:
        return self.dest_hotkey_ss58 is not None and self.dest_hotkey_ss58 != self.hotkey_ss58

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args, hotkey=self.hotkey_ss58)
        rao = (
            await _staked_rao(
                substrate,
                wallet,
                self.hotkey_ss58,
                self.origin_netuid,
                action="transfer",
                pinned_function=route["function"],
            )
            if self.amount_alpha == ALL
            else self.amount_alpha.rao
        )
        return await _compose_policy_staking(
            substrate, self.op, args, hotkey=self.hotkey_ss58, amount=rao
        )

    def summary(self) -> str:
        amount = "ALL alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        hotkey_note = (
            f" (landing on hotkey {self.dest_hotkey_ss58})" if self._changes_hotkey() else ""
        )
        return (
            f"transfer {amount} on netuid {self.origin_netuid} to "
            f"coldkey {self.dest_coldkey_ss58}{hotkey_note}"
        )

    def _landing_hotkey(self) -> str:
        return self.dest_hotkey_ss58 if self.dest_hotkey_ss58 is not None else self.hotkey_ss58

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out = ["transfers stake OWNERSHIP to another coldkey"]
        if self.amount_alpha == ALL:
            out.append("hands over the entire origin position")
        # Lock mass only follows same-subnet transfers; cross-subnet swaps have
        # their own availability checks and are left to the chain.
        if self.origin_netuid != self.dest_netuid:
            return out

        landing = self._landing_hotkey()
        (
            (_total, locked_rao, available_rao),
            sender_lock_hotkey,
            receiver_lock_hotkey,
            position_info,
        ) = await asyncio.gather(
            _availability_rao(substrate, signer_address, self.origin_netuid),
            _lock_hotkey(substrate, signer_address, self.origin_netuid),
            _lock_hotkey(substrate, self.dest_coldkey_ss58, self.dest_netuid),
            substrate.runtime_call(
                *StakeInfoRuntimeApi.get_stake_info_for_hotkey_coldkey_netuid,
                [self.hotkey_ss58, signer_address, self.origin_netuid],
            ),
        )
        position_rao = 0 if position_info is None else int(position_info.get("stake") or 0)
        amount_rao = position_rao if self.amount_alpha == ALL else int(self.amount_alpha.rao)

        if position_rao < amount_rao:
            out.append(
                f"origin hotkey {self.hotkey_ss58} holds only "
                f"{Balance.from_rao(position_rao, self.origin_netuid)} on netuid "
                f"{self.origin_netuid} — transfer will fail with NotEnoughStakeToWithdraw; "
                f"move stake onto this hotkey first, or pass a different origin hotkey"
            )

        if sender_lock_hotkey and locked_rao > 0 and sender_lock_hotkey != self.hotkey_ss58:
            out.append(
                f"your conviction lock on netuid {self.origin_netuid} targets "
                f"{sender_lock_hotkey}, but stake is leaving {self.hotkey_ss58} "
                f"(lock hotkey and stake hotkey can differ)"
            )

        if amount_rao > available_rao and locked_rao > 0:
            locked_moving = min(amount_rao - available_rao, locked_rao)
            out.append(
                f"{Balance.from_rao(locked_moving, self.origin_netuid)} locked alpha "
                f"will move with this transfer "
                f"({Balance.from_rao(available_rao, self.origin_netuid)} is free; "
                f"the rest pulls from the conviction lock)"
            )
            if receiver_lock_hotkey and receiver_lock_hotkey != landing:
                out.append(
                    f"receiver already locks to {receiver_lock_hotkey}; locked alpha "
                    f"can only land on that hotkey — pass "
                    f"--destination-hotkey {receiver_lock_hotkey} "
                    f"(current landing hotkey is {landing}) or transfer only the "
                    f"free amount"
                )
            elif not receiver_lock_hotkey and landing != (sender_lock_hotkey or landing):
                out.append(
                    f"receiver has no lock yet; locked alpha will create one on "
                    f"landing hotkey {landing}"
                )
        return out

    def touches_netuids(self) -> list[int]:
        return [self.origin_netuid, self.dest_netuid]

    def spend(self):
        from ._shared import spend

        return spend(self)


@register
@dataclass
class SetAutoStake(Intent):
    """Auto-stake future mining rewards on a subnet to a chosen hotkey.

    Sets the coldkey's autostake destination for the subnet: all future
    rewards earned there are automatically staked to the chosen hotkey
    (defaulting to the wallet's own hotkey) instead of accumulating unstaked.
    A configuration change only — it moves no funds by itself and applies just
    to that subnet. The hotkey must be registered on the subnet
    (``HotKeyNotRegisteredInSubNet``), and setting the hotkey that is
    already the destination fails (``SameAutoStakeHotkeyAlreadySet``). Call
    it again with a different hotkey to redirect; read the current setting
    back with the ``auto_stake`` read.
    """

    op = "set_auto_stake"
    signer = "coldkey"
    wraps = (("SubtensorModule", "set_coldkey_auto_stake_hotkey"),)

    netuid: int = field(metadata={"help": "Subnet whose future rewards are auto-staked."})
    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={"help": "Hotkey the rewards are staked to. Defaults to the wallet's own hotkey."},
    )

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(
            self, substrate, hotkey=self.hotkey_address(wallet, self.hotkey_ss58)
        )

    def summary(self) -> str:
        target = self.hotkey_ss58 or "the wallet hotkey"
        return f"auto-stake rewards on netuid {self.netuid} to {target}"


@register
@dataclass
class StakeIntoBasket(Intent):
    """Buy shares in a root-registered validator's basket with free TAO.

    Deploys TAO from the signing coldkey across the validator's basket and
    credits beta immediately. The hotkey must already hold a root seat
    (``HotKeyNotRegisteredInSubNet``). A curated fund follows its root
    weight vector; an uncurated fund mirrors current holdings by
    realizable value; an empty uncurated fund holds the deposit as the
    fund's root (TAO cash) slot. The share mint is priced on the
    realizable NAV the deposit added, so the depositor bears their own
    entry slippage and swap fees. The shares do not require or change
    root stake, and they do not change anyone's dividend accrual.
    Redeem them later with ``claim_root_with_hotkey``. Pass ``all`` to
    deploy the whole free balance minus the existential deposit and a
    small fee headroom. Fee (spec 469+): billed as if the fund had four
    rows (about τ0.005) while the 256-slot envelope is only reserved for
    admission; a refused deposit pays its pre-check reads.
    """

    op = "stake_into_basket"
    signer = "coldkey"
    wraps = (("SubtensorModule", "stake_into_basket"),)
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_tao",)

    hotkey_ss58: str = field(
        metadata={"help": "Root-registered validator whose basket receives the deposit."}
    )
    amount_tao: Money = field(
        metadata={
            "help": "How much of the coldkey's free balance to deploy into the "
            "basket, or `all` (everything minus the existential deposit and fee headroom)."
        }
    )

    def __post_init__(self):
        self.amount_tao = call_amount(
            self.amount_tao, self.wraps[0], "amount_staked", netuid=0, allow_all=True
        )

    async def build(self, substrate, wallet: Any):
        args = policy_arguments(self)
        route = _staking_route(self.op, args)
        rao = (
            await _stakeable_rao(substrate, wallet, route["function"])
            if self.amount_tao == ALL
            else self.amount_tao.rao
        )
        derived = None
        if route["needs_limit"] and not route["explicit_limit"]:
            derived = {
                "limit_price": partial(
                    _stake_price_limit_rao, substrate, self.netuid, self.rate_tolerance, True
                )
            }
        return await _compose_policy_staking(
            substrate, self.op, args, hotkey=self.hotkey_ss58, amount=rao, derived=derived
        )

    def summary(self) -> str:
        amount = "ALL free TAO" if self.amount_tao == ALL else str(self.amount_tao)
        return f"buy into {self.hotkey_ss58}'s basket with {amount}"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.amount_tao == ALL:
            return [
                "deploys the entire free balance (minus the existential deposit and fee headroom)"
            ]
        return []

    def spend(self):
        from ._shared import spend

        return spend(self)


@register
@dataclass
class RedeemBasket(Intent):
    """Redeem basket shares (beta) from one validator's fund directly to free TAO.

    Burns ``shares`` beta (1 beta = 10^9 raw units; bought and earned beta share one
    balance) or ``"all"`` for the full owed balance at execution, sells the matching
    pro-rata fraction of every non-dust holding, and credits realized TAO to your
    coldkey's free balance. Root stake, the root withdrawal hold, and separately owed
    deferred dividends stay untouched. Preview an exact slice with ``basket_redeem_preview``.
    """

    op = "redeem_basket"
    signer = "coldkey"
    wraps = (("SubtensorModule", "redeem_basket"),)
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("shares",)

    hotkey_ss58: str = field(metadata={"help": "Validator whose basket shares to redeem."})
    shares: Money = field(
        default=ALL,
        metadata={"help": "Beta shares to redeem (1 beta = 10^9 raw units), or `all`."},
    )
    min_tao_out: Money = field(
        default=0,
        metadata={
            "help": "Minimum TAO credited to free balance "
            "(`BasketMinOutNotMet` below it; 0 disables)."
        },
    )

    def __post_init__(self):
        self.shares = beta_amount(self.shares, allow_all=True)
        self.min_tao_out = call_amount(self.min_tao_out, self.wraps[0], "min_tao_out", netuid=0)

    async def build(self, substrate, wallet: Any):
        return await _compose_policy_staking(
            substrate, self.op, policy_arguments(self), hotkey=self.hotkey_ss58
        )

    def summary(self) -> str:
        qty = "ALL β" if self.shares == ALL else f"{self.shares} β"
        floor = cast(Balance, self.min_tao_out)
        note = f" (at least {floor} out)" if floor.rao > 0 else ""
        return f"redeem {qty} from {self.hotkey_ss58}'s basket to free TAO{note}"

    def affects_all_subnets(self) -> bool:
        return True


@register
@dataclass
class SwapBasket(Intent):
    """Rebalance a root validator's basket: sell one holding to buy another.

    Sells ``amount`` of the fund's ``origin_netuid`` holding for TAO and buys
    ``dest_netuid`` with it. Either side may be netuid 0, the fund's TAO cash
    slot. Fund shares and staker entitlements do not change; only the fund's
    composition moves. Signed by the coldkey that owns ``hotkey_ss58`` or by
    a ``BasketTrading`` proxy of it (the intended setup for a trader
    multisig).

    Guardrails enforced on chain: each AMM leg must fill fully within
    ``BasketTradeMaxSlippageBps`` of its configured price reference. The default
    is 2% against the strictest of the slow EMA, fast EMA, and spot. Governance
    can change the band and reference (``SlippageTooHigh`` on a breach). The TAO
    through the middle is taken from the fund's turnover bucket, which holds
    ``BasketDailyTurnoverCap`` of the fund's guarded NAV (each holding at
    the lower of its realizable value and its slow-moving-price value) and
    refills over ``BasketTradeRefillBlocks`` (7200 by default;
    ``BasketTurnoverBudgetExceeded``); the
    destination holding may not end above the ``BasketLiquidityCap`` share
    of the destination pool's alpha reserve (``BasketLiquidityCapExceeded``)
    nor above the ``BasketConcentrationCap`` share of the guarded NAV
    (``BasketConcentrationCapExceeded``). Trading
    must be enabled network-wide and not frozen for the hotkey. Query
    ``basket_trading_status`` for the remaining budget and
    ``validator_basket`` for current holdings before trading. Pass ``all``
    to sell the fund's whole origin holding (e.g. to clear a small balance).

    ``min_amount_out`` is your own floor on top of the protocol band: the
    buy leg must credit at least this much destination alpha (TAO when the
    destination is netuid 0), after fees, or the whole trade rolls back with
    ``BasketMinOutNotMet``. The default ``0`` sets no floor. ``btcli root
    swap`` derives it from a quote and ``--max-slippage``.

    Fee (spec 469+): the call declares a 256-row envelope for admission but is
    billed as if the fund had four rows and four queued credits to flush
    (about τ0.006), and a trade that is refused or rolls back pays only the
    pre-checks and the valuation sweep it did, never the envelope.
    """

    op = "swap_basket"
    signer = "coldkey"
    wraps = (("SubtensorModule", "swap_basket"),)
    mev_shield_default = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount",)

    hotkey_ss58: str = field(
        metadata={"help": "Root-registered validator whose basket to rebalance."}
    )
    origin_netuid: int = field(
        metadata={"help": "Subnet to sell out of (0 = the fund's TAO cash slot)."}
    )
    dest_netuid: int = field(
        metadata={"help": "Subnet to buy into (0 = the fund's TAO cash slot)."}
    )
    amount: Money = field(
        metadata={
            "help": "How much of the origin holding to sell, in the origin subnet's alpha "
            "(TAO when the origin is netuid 0), or `all` for the whole holding."
        }
    )
    min_amount_out: Money = field(
        default=0,
        metadata={
            "help": "Least amount the buy leg must credit, in the destination subnet's "
            "alpha (TAO when the destination is netuid 0), after fees; the trade rolls "
            "back with `BasketMinOutNotMet` below it. 0 (default) sets no floor. The "
            "configured protocol band applies regardless."
        },
    )

    def __post_init__(self):
        if int(self.origin_netuid) == int(self.dest_netuid):
            raise BittensorError("swap_basket: origin and destination netuid must differ")
        self.amount = call_amount(
            self.amount, self.wraps[0], "amount", netuid=self.origin_netuid, allow_all=True
        )
        self.min_amount_out = call_amount(
            self.min_amount_out, self.wraps[0], "min_amount_out", netuid=self.dest_netuid
        )

    async def _origin_holding_rao(self, substrate) -> int:
        rows = await substrate.runtime_call(
            *BetaBasketRuntimeApi.get_validator_basket, [self.hotkey_ss58]
        )
        for netuid, alpha, _tao in rows or []:
            if int(netuid) == int(self.origin_netuid):
                return int(alpha)
        return 0

    def touches_netuids(self) -> list[int]:
        return [self.origin_netuid, self.dest_netuid]

    async def build(self, substrate, wallet: Any):
        if self.amount == ALL:
            rao = await approved_staking_amount("swap_basket", "amount")
            if rao is None:
                rao = await self._origin_holding_rao(substrate)
            if rao <= 0:
                raise BittensorError(
                    f"nothing to sell: {self.hotkey_ss58}'s basket holds nothing on "
                    f"netuid {self.origin_netuid}"
                )
        else:
            rao = cast(Balance, self.amount).rao
        return await _compose_policy_staking(
            substrate, self.op, policy_arguments(self), hotkey=self.hotkey_ss58, amount=rao
        )

    def summary(self) -> str:
        amount = "the whole holding" if self.amount == ALL else str(self.amount)
        floor = cast(Balance, self.min_amount_out)
        note = f" (at least {floor} out)" if floor.rao > 0 else ""
        return (
            f"rebalance {self.hotkey_ss58}'s basket: sell {amount} on netuid "
            f"{self.origin_netuid} to buy netuid {self.dest_netuid}{note}"
        )


@register
@dataclass
class SwapBasketMany(Intent):
    """Atomically execute up to 128 legs of one validator basket rebalance.

    The runtime flushes queued dividends and values the fund once, then applies every
    ``swap_basket`` guardrail to each leg in order. If any leg fails, all trade legs roll
    back; the dividend flush remains settled. Each leg is an object with
    ``origin_netuid``, ``dest_netuid``, ``amount``, and optional ``min_amount_out``.
    Amounts use the origin subnet's alpha unit and floors use the destination subnet's
    alpha unit (TAO for netuid 0).
    """

    op = "swap_basket_many"
    signer = "coldkey"
    wraps = (("SubtensorModule", "swap_basket_many"),)
    mev_shield_default = True

    hotkey_ss58: str = field(
        metadata={"help": "Root-registered validator whose basket to rebalance."}
    )
    legs: list[dict] = field(
        metadata={
            "help": "One to 128 ordered trade objects: origin_netuid, dest_netuid, "
            "amount, and optional min_amount_out. The entire trade sequence is atomic."
        }
    )

    def __post_init__(self):
        if not isinstance(self.legs, (list, tuple)):
            raise BittensorError("swap_basket_many: legs must be a nonempty list")
        for index, leg in enumerate(self.legs):
            if not isinstance(leg, dict):
                raise BittensorError(f"swap_basket_many: leg {index} must be an object")
        try:
            evaluate_policy(
                "financial.basket_legs",
                {
                    "legs": [
                        {
                            "origin_netuid": leg.get("origin_netuid"),
                            "dest_netuid": leg.get("dest_netuid"),
                            "amount_rao": 0,
                            "min_out_rao": 0,
                            "fields": list(leg),
                        }
                        for leg in self.legs
                    ]
                },
            )
        except (ValueError, TypeError) as error:
            raise BittensorError(str(error)) from None
        self.legs = [
            {
                "origin_netuid": int(leg["origin_netuid"]),
                "dest_netuid": int(leg["dest_netuid"]),
                "amount": alpha_amount(leg["amount"], int(leg["origin_netuid"])),
                "min_amount_out": alpha_amount(
                    leg.get("min_amount_out", 0), int(leg["dest_netuid"])
                ),
            }
            for leg in self.legs
        ]

    def _policy_legs(self):
        try:
            return evaluate_policy(
                "financial.basket_legs",
                {
                    "legs": [
                        {
                            "origin_netuid": leg["origin_netuid"],
                            "dest_netuid": leg["dest_netuid"],
                            "amount_rao": cast(Balance, leg["amount"]).rao,
                            "min_out_rao": cast(Balance, leg["min_amount_out"]).rao,
                        }
                        for leg in self.legs
                    ]
                },
            )
        except (ValueError, TypeError) as error:
            raise BittensorError(str(error)) from None

    def touches_netuids(self) -> list[int]:
        return self._policy_legs()["netuids"]

    async def build(self, substrate, wallet: Any):
        legs = [
            (origin, dest, int(amount), int(min_out))
            for origin, dest, amount, min_out in self._policy_legs()["legs"]
        ]
        return await substrate.compose(
            calls.SubtensorModule.swap_basket_many(hotkey=self.hotkey_ss58, legs=legs)
        )

    def summary(self) -> str:
        return f"rebalance {self.hotkey_ss58}'s basket atomically across {len(self.legs)} legs"
