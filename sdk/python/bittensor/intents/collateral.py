"""Miner collateral intents: voluntary top-ups and the self-maintaining floor."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from functools import partial
from typing import Any, ClassVar, Optional

from .._generated import storage as st
from .._generated.calls import Call
from .._generated.runtime_apis import StakeInfoRuntimeApi
from .._pinned import approved_staking_amount, compose_staking_call
from ..result import BittensorError
from ..signing import public_view
from ._money import ALL, UNBOUNDED, Money, Spend, alpha_amount
from .base import Intent
from .registry import register
from .staking import (
    DEFAULT_RATE_TOLERANCE,
    RATE_TOLERANCE_HELP,
    _availability_rao,
    _check_rate_tolerance,
    _stake_limit_price_rao,
)


async def _free_collateral_rao(substrate, wallet: Any, hotkey_ss58: str, netuid: int) -> int:
    """Free alpha on ``hotkey_ss58`` at ``netuid`` that ``add_collateral`` may lock.

    Resolves ``amount = "all"`` so the call locks existing free stake only and
    does not buy a TAO shortfall for alpha that is already miner-collateralized
    or pinned by a conviction lock. Mirrors the chain's
    ``available_to_unstake_from_hotkey``: the hotkey's stake minus its miner
    collateral, capped by the coldkey's subnet-wide available (total minus
    conviction-locked mass minus all miner collateral on the subnet).
    """
    coldkey = public_view(wallet, "coldkey").ss58_address
    info, state, (_total, _conviction_locked, available) = await asyncio.gather(
        substrate.runtime_call(
            *StakeInfoRuntimeApi.get_stake_info_for_hotkey_coldkey_netuid,
            [hotkey_ss58, coldkey, netuid],
        ),
        substrate.query(*st.SubtensorModule.MinerCollateral, [netuid, hotkey_ss58, coldkey]),
        _availability_rao(substrate, coldkey, netuid),
    )
    stake = 0 if info is None else int(info.get("stake") or 0)
    collateral = int((state or {}).get("locked") or 0)
    position_free = max(stake - collateral, 0)
    # Coldkey-wide ``available`` already subtracts conviction locks and every
    # miner-collateral bond on the subnet; never request more than that pool.
    rao = min(position_free, available)
    if rao <= 0:
        raise BittensorError(
            f"nothing to lock as collateral: no free alpha on {hotkey_ss58} at netuid {netuid}"
        )
    return rao


@register
@dataclass
class AddCollateral(Intent):
    """Lock additional miner collateral on your own hotkey.

    Tops up the hotkey's registration collateral on the subnet — for example
    to meet a validator-published per-machine requirement on resource
    subnets. Prefers free alpha already staked on that hotkey and only buys
    the shortfall with TAO from the coldkey. The signing coldkey must own
    the hotkey. The locked alpha is real stake (it appreciates with the
    subnet pool) but is not withdrawable: it is released back to free stake
    through earned emission at the drain ratio snapshot the hotkey already
    carries, survives deregistration, and is credited against the collateral
    requirement on re-registration. There is no direct withdrawal path —
    see ``set_min_collateral`` for maintaining a level without re-locking
    drained funds.

    Any TAO→alpha buy is fill-or-kill against ``rate_tolerance`` above spot
    and must be submitted MEV-shielded — collateral purchases are not allowed
    to clear unshielded at an unbounded AMM price.
    """

    op = "add_collateral"
    signer = "coldkey"
    wraps = (("SubtensorModule", "add_collateral"),)
    mev_shield_default = True
    mev_shield_required = True
    all_amount_fields: ClassVar[tuple[str, ...]] = ("amount_alpha",)

    netuid: int = field(metadata={"help": "Subnet to lock collateral on."})
    amount_alpha: Money = field(
        metadata={
            "help": (
                "Alpha of collateral to add, or ``all`` for every free alpha "
                "on the hotkey (not already miner-collateralized and not "
                "pinned by a conviction lock). Uses free stake first; only a "
                "shortfall is bought with TAO."
            )
        },
    )
    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={
            "help": "Miner hotkey the collateral attaches to. Defaults to the wallet hotkey."
        },
    )
    rate_tolerance: float = field(
        default=DEFAULT_RATE_TOLERANCE, metadata={"help": RATE_TOLERANCE_HELP}
    )

    def __post_init__(self):
        self.amount_alpha = alpha_amount(self.amount_alpha, self.netuid, allow_all=True)
        _check_rate_tolerance(self.rate_tolerance)

    async def build(self, substrate, wallet: Any):
        hotkey = self.hotkey_address(wallet, self.hotkey_ss58)
        if self.amount_alpha == ALL:
            rao = await approved_staking_amount("add_collateral", "alpha")
            if rao is None:
                rao = await _free_collateral_rao(substrate, wallet, hotkey, self.netuid)
        else:
            rao = self.amount_alpha.rao
        return await compose_staking_call(
            substrate,
            "add_collateral",
            dict(
                netuid=self.netuid,
                hotkey=hotkey,
                alpha=rao,
            ),
            derived={
                "limit_price": partial(
                    _stake_limit_price_rao, substrate, self.netuid, 1 + self.rate_tolerance
                )
            },
        )

    def summary(self) -> str:
        amount = "ALL free alpha" if self.amount_alpha == ALL else str(self.amount_alpha)
        return (
            f"lock {amount} as collateral on netuid {self.netuid}"
            f" (fails if price moves >{self.rate_tolerance:.2%})"
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.amount_alpha == ALL:
            return [
                "locks every free alpha on this hotkey "
                "(excludes miner collateral and conviction-locked stake)"
            ]
        return []

    def spend(self) -> Spend:
        # May buy a TAO shortfall when free alpha on the hotkey is insufficient;
        # exact spend needs a stake read, so a spend cap blocks until raised.
        return UNBOUNDED


@register
@dataclass
class SetMinCollateral(Intent):
    """Set the self-maintaining collateral floor for your hotkey on a subnet.

    The collateral drain never releases the lock below the floor, and while
    the lock is under it, earned emission is captured into the lock until
    the floor is met — so a miner tracking a validator-published collateral
    requirement does not need to keep re-locking drained funds. Raising the
    floor above the current lock does not require fresh capital: the shortfall
    fills from future emission (use ``add_collateral`` to fund it
    immediately). Zero clears the floor and restores pure drain behavior.
    """

    op = "set_min_collateral"
    signer = "coldkey"
    wraps = (("SubtensorModule", "set_min_collateral"),)

    netuid: int = field(metadata={"help": "Subnet the floor applies to."})
    min_alpha: Money = field(metadata={"help": "The floor, in the subnet's alpha. Zero clears it."})
    hotkey_ss58: Optional[str] = field(
        default=None,
        metadata={"help": "Miner hotkey the floor applies to. Defaults to the wallet hotkey."},
    )

    def __post_init__(self):
        self.min_alpha = alpha_amount(self.min_alpha, self.netuid)

    async def build(self, substrate, wallet: Any):
        hotkey = self.hotkey_address(wallet, self.hotkey_ss58)
        return await substrate.compose(
            Call(
                "SubtensorModule",
                "set_min_collateral",
                {"netuid": self.netuid, "hotkey": hotkey, "min_locked": self.min_alpha.rao},
            )
        )

    def summary(self) -> str:
        return f"set collateral floor to {self.min_alpha} on netuid {self.netuid}"
