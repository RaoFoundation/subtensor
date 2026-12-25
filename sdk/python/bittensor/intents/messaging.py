"""On-chain account messaging authority: public space channel and moderator configuration."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Optional

from .._generated import calls
from ..balance import Balance
from .base import Intent
from .registry import register


def _encode_post_rule(rule: Any) -> Any:
    if isinstance(rule, str):
        if rule not in ("Staked", "Neurons", "Validators", "Moderators"):
            raise ValueError(
                f"unknown PostRule {rule!r}; expected one of: "
                "'Staked', 'Neurons', 'Validators', 'Moderators', or {'MinStake': rao}"
            )
        return rule
    if isinstance(rule, dict) and "MinStake" in rule:
        amount = rule["MinStake"]
        rao = amount.rao if isinstance(amount, Balance) else int(amount)
        return {"MinStake": rao}
    raise ValueError(
        "PostRule must be 'Staked', 'Neurons', 'Validators', 'Moderators', or {'MinStake': rao}"
    )


@register
@dataclass
class SetMessagingSpace(Intent):
    """Configure channels and extra moderators for a public messaging space.

    ``netuid=None`` targets the general space (requires Root/Sudo); ``netuid=<int>``
    targets that subnet's space (requires subnet owner or lease beneficiary).
    """

    op = "set_messaging_space"
    signer = "coldkey"
    origin = "subnet_owner"
    cli_example = "btcli message configure"
    wraps = (("SubtensorModule", "set_messaging_space"),)

    channels: list[dict] = field(
        metadata={
            "help": (
                "1..=32 channels sorted by ascending u16 id: "
                "[{'id': 0, 'name': 'general', 'post': 'Staked'}]."
            )
        }
    )
    netuid: Optional[int] = field(
        default=None,
        metadata={"help": "Subnet netuid, or None/null for the general space (root-only)."},
    )
    moderators: list[str] = field(
        default_factory=list,
        metadata={"help": "Up to 16 unique extra moderator SS58 addresses."},
    )

    def __post_init__(self) -> None:
        if self.netuid is None:
            self.origin = "root"

    async def build(self, substrate, wallet: Any):
        encoded_channels = [
            {
                "id": int(ch["id"]),
                "name": (
                    ch["name"].encode("utf-8") if isinstance(ch["name"], str) else bytes(ch["name"])
                ),
                "post": _encode_post_rule(ch.get("post", "Staked")),
            }
            for ch in self.channels
        ]
        config = {
            "channels": encoded_channels,
            "moderators": list(self.moderators),
        }
        return await substrate.compose(
            calls.SubtensorModule.set_messaging_space(
                netuid=self.netuid,
                config=config,
            )
        )

    def summary(self) -> str:
        target = "general space" if self.netuid is None else f"subnet {self.netuid} space"
        return f"configure {target} ({len(self.channels)} channels, {len(self.moderators)} mods)"
