"""On-chain remarks: a signed public statement from an account."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from .._generated import calls
from .base import Intent
from .registry import register


@register
@dataclass
class Remark(Intent):
    """Record a text remark on chain from the coldkey.

    The text is sent as its UTF-8 bytes in a ``System.remark_with_event``
    extrinsic. The call changes no state, but the block keeps the extrinsic and
    a ``System.Remarked`` event with the dispatching account (the proxied
    account when sent through a proxy) and the blake2-256 hash of the text, so
    anyone can check that the account sent that text at that block. This works
    for every key type the wallet signs with, including post-quantum coldkeys.
    A proxy needs an ``Any``, ``NonCritical``, ``NonTransfer`` or
    ``NonFungible`` grant to send it; narrower proxy types such as ``Owner``
    do not allow remarks.
    """

    op = "remark"
    signer = "coldkey"
    wraps = (("System", "remark_with_event"),)

    remark: str = field(metadata={"help": "Text to record on chain."})

    async def build(self, substrate, wallet: Any):
        return await substrate.compose(calls.System.remark_with_event(remark=self.remark.encode()))

    def summary(self) -> str:
        return f"record the remark {self.remark!r} on chain"
