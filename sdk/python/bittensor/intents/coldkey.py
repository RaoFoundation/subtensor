"""Coldkey swap: migrate everything a coldkey owns to a new coldkey in one call."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from typing import Any, Optional

from .._generated import calls
from .._generated.runtime_apis import StakeInfoRuntimeApi
from .._transport.errors import StorageFunctionNotFound
from ..balance import Balance
from ..hashed import raw_bytes
from ..sp_core import ss58_decode
from ._money import UNBOUNDED, Spend
from .base import Intent, IntentPreflight
from .registry import register

SWAP_RUNTIME_UNAVAILABLE = (
    "one-call coldkey swaps require runtime v500. Until activation, use a "
    "pre-v500 btcli to announce the swap and execute it after the delay"
)


async def swap_destination_preflight(
    substrate, destination: str, source: str | None, block_hash: str
) -> tuple[list[str], list[str]]:
    owner, pallet_id = await asyncio.gather(
        substrate.storage_exists("SubtensorModule", "Owner", [destination], block_hash),
        substrate.constant("SubtensorModule", "SubtensorPalletId", block_hash),
    )
    blocks, warnings = [], []
    if source is not None and ss58_decode(destination) == ss58_decode(source):
        blocks.append("the destination is the same account as the source")
    if owner:
        blocks.append("the destination is a registered hotkey")
    if pallet_id is not None:
        escrow = (b"modl" + raw_bytes(pallet_id) + b"beta/esc").ljust(32, b"\0")
        if ss58_decode(destination) == escrow:
            blocks.append("the destination is the protocol's beta escrow account")
    try:
        locks = await substrate.query_map("SubtensorModule", "Lock", [destination], block_hash)
    except StorageFunctionNotFound:
        locks = ()
    # Match the v500 scan bound and dust threshold in the pallet's admission check.
    if len(locks) > 128:
        blocks.append("the destination has too many conviction-lock records for one swap")
    elif not blocks:
        netuids = {int(key[0]) for key, _ in locks}
        for netuid in sorted(netuids):
            rolled = await substrate.runtime_call(
                *StakeInfoRuntimeApi.get_coldkey_lock, [destination, netuid], block_hash
            )
            if rolled is not None:
                conviction = rolled["conviction"]
                conviction_rao = (
                    int(conviction["bits"]) >> 64
                    if isinstance(conviction, dict)
                    else int(conviction)
                )
                if int(rolled["locked_mass"]) >= 100 or conviction_rao >= 100:
                    blocks.append(
                        f"the destination has an active conviction lock on subnet {netuid}"
                    )
                    break
        if len(netuids) < len(locks):
            # This runtime API projects only the first row per subnet.
            warnings.append(
                "the destination has multiple locks on a subnet; the chain checks all rows"
            )
    return blocks, warnings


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
        try:
            return await substrate.compose(
                calls.SubtensorModule.swap_coldkey(destination_coldkey=self.new_coldkey_ss58)
            )
        except ValueError as error:
            if 'missing call param "old_coldkey" for SubtensorModule.swap_coldkey' in str(error):
                raise ValueError(SWAP_RUNTIME_UNAVAILABLE) from error
            raise

    async def preflight(
        self, substrate, dispatch_origin, fee_payer, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        if ss58_decode(dispatch_origin) == ss58_decode(self.new_coldkey_ss58):
            preview.blocks.append("the destination is the same account as the source")
            return preview

        block_hash = await substrate.block_hash()
        account, cost = await asyncio.gather(
            substrate.query("System", "Account", [self.new_coldkey_ss58], block_hash),
            substrate.constant("SubtensorModule", "KeySwapCost", block_hash),
        )
        balance = (account or {}).get("data") or {}
        facts = [
            ("Key swap cost", f"{Balance.from_rao(int(cost))} recycled on success"),
            ("Destination free TAO", str(Balance.from_rao(int(balance.get("free", 0))))),
            ("Destination reserved TAO", str(Balance.from_rao(int(balance.get("reserved", 0))))),
        ]
        preview.facts.extend(facts)
        preview.effects.extend(f"{key}: {value}" for key, value in facts)
        blocks, warnings = await swap_destination_preflight(
            substrate, self.new_coldkey_ss58, dispatch_origin, block_hash
        )
        preview.blocks.extend(blocks)
        preview.warnings.extend(warnings)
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
