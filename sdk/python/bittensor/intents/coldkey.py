"""Coldkey swap: migrate everything a coldkey owns to a new coldkey.

Swapping into a fresh coldkey completes in one call; an already-existing
destination must first grant one-shot consent with ``allow_coldkey_swap_from``.
New announcements are closed. A swap announced earlier is still finished with
``swap_coldkey_announced``, and can be cleared or disputed; a V2 announcement's
destination reservation can be released.
"""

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
    the destination already holds. If the destination already exists on chain
    (other than a blank hashed account registered by the signing coldkey, fresh
    pure proxy, or an account controlled by the signing coldkey via an immediate
    ``Any`` proxy), the destination must first grant one-shot consent via
    ``SubtensorModule::allow_coldkey_swap_from``. Reserved TAO, such as proxy
    deposits, and proxy grants stay with the old coldkey. The destination must
    differ from the signing coldkey, must not be a hotkey or protocol account,
    must not hold active locks or keep a different lock mode on a subnet where
    the signing coldkey holds a lock, and the combined swap work must fit one
    call.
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
            (
                "if the destination already exists on chain, it must first grant consent"
                " via allow_coldkey_swap_from"
            ),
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
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        return f"SWAP coldkey to {self.new_coldkey_ss58} (moves all ownership)"

    def spend(self) -> Spend:
        # The whole transferable balance leaves, so a spend cap blocks the swap.
        return UNBOUNDED

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return [
            "irreversible: balance, stake, and subnet ownership move to the new coldkey",
            "the new coldkey must match the announced hash exactly",
        ]

    def affects_all_subnets(self) -> bool:
        from ._shared import metadata

        return metadata(self)["affects_all_subnets"]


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
        from ._shared import simple_call

        return await simple_call(self, substrate)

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
        from ._shared import simple_call

        return await simple_call(self, substrate)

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
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        return "release this account's coldkey-swap destination reservation"


@register
@dataclass
class AllowColdkeySwapFrom(Intent):
    """Grant or revoke one-shot consent for another coldkey to swap into this coldkey.

    Signed by the **destination** coldkey before ``swap_coldkey`` when the
    destination already exists on chain. Pass ``source_coldkey_ss58`` to allow
    that source coldkey to merge into this account once (consumed atomically on
    swap), or omit it / pass ``None`` to revoke any pending consent.
    """

    op = "allow_coldkey_swap_from"
    signer = "coldkey"
    wraps = (("SubtensorModule", "allow_coldkey_swap_from"),)

    source_coldkey_ss58: Optional[str] = field(
        default=None,
        metadata={
            "help": "Source coldkey permitted to swap into this coldkey once; omit to revoke."
        },
    )

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(
            calls.SubtensorModule.allow_coldkey_swap_from(source_coldkey=self.source_coldkey_ss58)
        )

    def summary(self) -> str:
        if self.source_coldkey_ss58 is None:
            return "revoke coldkey-swap destination consent"
        return f"allow coldkey swap from {self.source_coldkey_ss58} into this coldkey"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.source_coldkey_ss58 is None:
            return []
        return [
            f"permits {self.source_coldkey_ss58} to merge its coldkey state into this account once"
        ]
