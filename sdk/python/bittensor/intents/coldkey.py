"""Coldkey swap: migrate everything a coldkey owns to a new coldkey in one call."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from typing import Any, Optional

from .._generated import calls
from .._transport.errors import StorageFunctionNotFound
from ..balance import Balance
from ..sp_core import ss58_decode
from ._money import UNBOUNDED, Spend
from .base import Intent, IntentPreflight
from .registry import register


async def _coldkey_swap_cost(substrate, block_hash: Optional[str]) -> int:
    try:
        cost = await substrate.query(
            "TransactionFeeParameters", "ColdkeySwapCost", block_hash=block_hash
        )
    except StorageFunctionNotFound:
        cost = await substrate.constant("SubtensorModule", "KeySwapCost", block_hash)
    return int(cost)


@register
@dataclass
class SwapColdkey(Intent):
    """Swap this coldkey to a new coldkey, immediately.

    Moves the signing coldkey's transferable TAO, stake, locks, subnet
    ownership, and hotkeys to ``new_coldkey_ss58``, merging with any assets
    the destination already holds. Reserved TAO, such as proxy deposits, and
    proxy grants stay with the old coldkey. The destination must differ from the
    signing coldkey, must not be a hotkey, must not hold active locks or keep a
    different lock mode on a subnet where the signing coldkey holds a lock, and
    the combined swap work must fit one call.
    Only a completed swap is charged the key-swap cost (0.1 TAO, recycled).
    Irreversible once included. Before swapping, be certain you control the
    new coldkey and have its mnemonic backed up.
    """

    op = "swap_coldkey"
    signer = "coldkey"
    wraps = (("SubtensorModule", "swap_coldkey"),)

    new_coldkey_ss58: str = field(
        metadata={"help": "Coldkey receiving everything this coldkey owns."}
    )
    hashed_descriptor: Optional[str] = field(
        default=None,
        metadata={"help": "Public descriptor hex for a remote hashed destination's registration."},
    )

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.SubtensorModule.swap_coldkey(destination_coldkey=self.new_coldkey_ss58)
        )

    async def preflight(
        self, substrate, dispatch_origin, fee_payer, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        block_hash = await substrate.block_hash()
        account, cost = await asyncio.gather(
            substrate.query("System", "Account", [self.new_coldkey_ss58], block_hash),
            _coldkey_swap_cost(substrate, block_hash),
        )
        balance = (account or {}).get("data") or {}
        facts = [
            ("Key swap cost", f"{Balance.from_rao(cost)} recycled on success"),
            ("Destination free TAO", str(Balance.from_rao(int(balance.get("free", 0))))),
            ("Destination reserved TAO", str(Balance.from_rao(int(balance.get("reserved", 0))))),
        ]
        preview.facts.extend(facts)
        preview.effects.extend(f"{key}: {value}" for key, value in facts)
        payer = ss58_decode(fee_payer)
        if payer != ss58_decode(dispatch_origin):
            # A rejected proxy grant is charged the swap's full declared weight.
            delegations, _deposit = await substrate.query(
                "Proxy", "Proxies", [dispatch_origin], block_hash
            ) or ([], 0)
            grants = {
                (str(d["proxy_type"]), int(d["delay"]))
                for d in delegations
                if ss58_decode(str(d["delegate"])) == payer
            }
            if grants and ("Any", 0) not in grants:
                preview.blocks.append(
                    "a proxied coldkey swap needs an Any proxy grant with delay 0"
                )
        return preview

    def summary(self) -> str:
        return f"SWAP coldkey to {self.new_coldkey_ss58} (moves all ownership)"

    def spend(self) -> Spend:
        # The whole transferable balance leaves, so a spend cap blocks the swap.
        return UNBOUNDED

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return [
            "irreversible: balance, stake, and subnet ownership move to the new coldkey",
            "make sure you control the new coldkey and have its mnemonic backed up",
            "if the destination already holds assets, the swap merges into it",
        ]

    def affects_all_subnets(self) -> bool:
        return True
