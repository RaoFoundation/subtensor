"""Coldkey swap: migrate everything a coldkey owns to a new coldkey in one call.

New announcements are closed. A swap announced earlier is still finished with
``swap_coldkey_announced``, and can be cleared or disputed; a V2 announcement's
destination reservation can be released.
"""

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
    async def destination_state(item):
        try:
            return await substrate.query("SubtensorModule", item, [destination], block_hash)
        except StorageFunctionNotFound:
            return None

    owner, reservation, pallet_id = await asyncio.gather(
        substrate.storage_exists("SubtensorModule", "Owner", [destination], block_hash),
        destination_state("ColdkeySwapDestinationReservations"),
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
    if reservation and source is None:
        warnings.append("check whether the nested swap origin owns the destination reservation")
    elif reservation and source is not None and ss58_decode(reservation) != ss58_decode(source):
        announcement, ttl, best = await asyncio.gather(
            substrate.query(
                "SubtensorModule", "ColdkeySwapAnnouncements", [reservation], block_hash
            ),
            substrate.query("SubtensorModule", "ColdkeySwapReannouncementDelay", [], block_hash),
            substrate.block_number(),
        )
        if announcement and best <= int(announcement[0]) + int(ttl):
            blocks.append("the destination is reserved by another coldkey's swap announcement")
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

        async def swap_state(item):
            try:
                return await substrate.query("SubtensorModule", item, [dispatch_origin], block_hash)
            except StorageFunctionNotFound:
                return None

        announcement, dispute, account, cost = await asyncio.gather(
            swap_state("ColdkeySwapAnnouncements"),
            swap_state("ColdkeySwapDisputes"),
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
        if announcement is not None or dispute is not None:
            preview.blocks.append("the source has a swap announcement, dispute, or recovery lock")
        else:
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


@register
@dataclass
class SwapColdkeyAnnounced(Intent):
    """Execute a previously announced coldkey swap (after the delay has passed).

    Finishes a swap announced before announcements closed: confirms the new
    coldkey and moves everything the signing coldkey owns — balance, stake, and subnet ownership
    — to it (merging with any assets already on the destination). Irreversible
    once included. The revealed key must hash to exactly what
    the announcement committed to, and the call fails if the
    announcement delay has not elapsed, no announcement exists, or the swap
    is frozen by a dispute. After it succeeds, the old coldkey is empty; all
    future operations sign with the new coldkey.
    """

    op = "swap_coldkey_announced"
    signer = "coldkey"
    wraps = (("SubtensorModule", "swap_coldkey_announced"),)

    new_coldkey_ss58: str = field(
        metadata={
            "help": "Coldkey receiving everything; must match the previously announced "
            "hash exactly."
        }
    )

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.SubtensorModule.swap_coldkey_announced(new_coldkey=self.new_coldkey_ss58)
        )

    def summary(self) -> str:
        return f"SWAP coldkey to {self.new_coldkey_ss58} (moves all ownership)"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return [
            "irreversible: balance, stake, and subnet ownership move to the new coldkey",
            "the new coldkey must match the announced hash exactly",
        ]

    def affects_all_subnets(self) -> bool:
        return True


@register
@dataclass
class ClearColdkeySwapAnnouncement(Intent):
    """Cancel a pending coldkey swap announcement (after the reannouncement delay).

    Withdraws this coldkey's own pending swap announcement so the swap can no
    longer be executed — use it if you announced to the wrong key or changed
    your mind. Only clearable once the current block reaches the swap's
    execute block plus the reannouncement delay — i.e. roughly the
    announcement delay (~5 days) PLUS the reannouncement delay (~1 day) after
    announcing — so it cannot be used to rapidly cycle announcements. Nothing
    moves; use ``swap_coldkey`` for a new swap, since announcements are closed. If the
    announcement was made by an attacker, ``dispute_coldkey_swap`` is the
    right call instead.
    """

    op = "clear_coldkey_swap_announcement"
    signer = "coldkey"
    wraps = (("SubtensorModule", "clear_coldkey_swap_announcement"),)

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.SubtensorModule.clear_coldkey_swap_announcement())

    def summary(self) -> str:
        return "clear the pending coldkey swap announcement"


@register
@dataclass
class DisputeColdkeySwap(Intent):
    """Freeze this coldkey entirely until root resolves the dispute.

    The recovery path for a compromised coldkey: if a swap was announced on
    your coldkey that you did not initiate, disputing freezes the account
    entirely — the chain rejects ALL signed extrinsics from it, including
    executing the swap, clearing the announcement, or disputing again — until
    root clears the state via ``reset_coldkey_swap``. Sign it from the
    affected coldkey itself. It does not cancel the announcement or move
    anything — it locks the situation so an attacker cannot complete the
    takeover while governance investigates; only root can unfreeze. Use
    ``clear_coldkey_swap_announcement`` instead to withdraw an announcement
    you made yourself.
    """

    op = "dispute_coldkey_swap"
    signer = "coldkey"
    wraps = (("SubtensorModule", "dispute_coldkey_swap"),)

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.SubtensorModule.dispute_coldkey_swap())

    def summary(self) -> str:
        return "dispute the pending coldkey swap (freezes it for governance)"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return ["blocks the swap until the triumvirate resolves the dispute"]


@register
@dataclass
class ReleaseOwnColdkeySwapDestinationReservation(Intent):
    """Free a coldkey-swap destination reservation that names this account.

    Announce exclusively reserves its destination so a third party cannot
    register that address as a hotkey during the delay. If someone else
    announced a swap into your coldkey (or you no longer want the hold), sign
    this from the reserved destination to drop exclusivity. The announcer's
    announcement may still exist; reservations also expire after
    ``when + reannouncement delay``.
    """

    op = "release_own_coldkey_swap_destination_reservation"
    signer = "coldkey"
    wraps = (("SubtensorModule", "release_own_coldkey_swap_destination_reservation"),)

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.SubtensorModule.release_own_coldkey_swap_destination_reservation()
        )

    def summary(self) -> str:
        return "release this account's coldkey-swap destination reservation"
