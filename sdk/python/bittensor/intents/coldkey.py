"""Coldkey swap: migrate everything a coldkey owns to a new coldkey in one call."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Optional

from .._generated import calls
from ._money import UNBOUNDED, Spend
from .base import Intent
from .registry import register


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
            calls.SubtensorModule.swap_coldkey(new_coldkey=self.new_coldkey_ss58)
        )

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
