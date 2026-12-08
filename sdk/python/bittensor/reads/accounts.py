"""Account reads: balances, proxies, multisig operations."""

from __future__ import annotations

from typing import Optional

from .._generated import constants
from .._generated import storage as st
from ..balance import Balance
from .base import read


@read(
    "balance",
    {"coldkey_ss58": "string"},
    category="Accounts & keys",
    param_docs={"coldkey_ss58": "Coldkey whose free balance to read."},
)
async def balance(view, coldkey_ss58: str) -> Balance:
    """Free TAO balance of a coldkey address."""
    account = await view.query(st.System.Account, [coldkey_ss58])
    return Balance.from_rao(int(account["data"]["free"]))


@read(
    "balances",
    {"coldkey_ss58s": "array"},
    category="Accounts & keys",
    param_docs={"coldkey_ss58s": "Coldkeys whose free balances to read."},
)
async def balances(view, coldkey_ss58s: list[str]) -> dict[str, Balance]:
    """Free TAO balance for several coldkey addresses in one batched request."""
    accounts = await view.query_batch(st.System.Account, [[a] for a in coldkey_ss58s])
    return {
        address: Balance.from_rao(int(account["data"]["free"]) if account else 0)
        for address, account in zip(coldkey_ss58s, accounts)
    }


@read("existential_deposit", {}, category="Accounts & keys")
async def existential_deposit(view) -> Balance:
    """Minimum balance an account must keep to stay alive."""
    value = await view.constant(constants.Balances.ExistentialDeposit)
    return Balance.from_rao(int(value))


@read(
    "proxies",
    {"coldkey_ss58": "string"},
    category="Accounts & keys",
    param_docs={"coldkey_ss58": "Account whose proxy delegations to list."},
)
async def proxies(view, coldkey_ss58: str) -> dict:
    """Proxy delegations of an account: who may sign on its behalf, and the reserved deposit."""
    value = await view.query(st.Proxy.Proxies, [coldkey_ss58])
    delegations, deposit = value or ([], 0)
    return {
        "proxies": [
            {
                "delegate": str(d["delegate"]),
                "proxy_type": str(d["proxy_type"]),
                "delay": int(d["delay"]),
            }
            for d in delegations
        ],
        "deposit": Balance.from_rao(int(deposit)),
    }


@read(
    "proxy_announcements",
    {"delegate_ss58": "string"},
    category="Accounts & keys",
    param_docs={
        "delegate_ss58": "Delegate whose pending Proxy.announce entries to list "
        "(announcements are keyed by the announcing delegate)."
    },
)
async def proxy_announcements(view, delegate_ss58: str) -> dict:
    """Pending delayed-proxy announcements made by a delegate, plus reserved deposit."""
    value = await view.query(st.Proxy.Announcements, [delegate_ss58])
    pending, deposit = value or ([], 0)
    return {
        "announcements": [
            {
                "real": str(item["real"]),
                "call_hash": str(item["call_hash"]),
                "height": int(item["height"]),
            }
            for item in pending
        ],
        "deposit": Balance.from_rao(int(deposit)),
    }


@read(
    "multisig",
    {"account_ss58": "string", "call_hash": "string"},
    category="Accounts & keys",
    param_docs={
        "account_ss58": "Multisig account the pending operation belongs to.",
        "call_hash": "Hash of the multisig call, as 0x-prefixed or bare hex.",
    },
)
async def multisig(view, account_ss58: str, call_hash: str) -> Optional[dict]:
    """A pending multisig operation (opening timepoint, approvals, depositor), or None."""
    ch = call_hash if call_hash.startswith("0x") else "0x" + call_hash
    value = await view.query(st.Multisig.Multisigs, [account_ss58, ch])
    if not value:
        return None
    when = value.get("when") or {}
    return {
        "timepoint": {"height": int(when.get("height", 0)), "index": int(when.get("index", 0))},
        "deposit": Balance.from_rao(int(value.get("deposit") or 0)),
        "depositor": str(value.get("depositor")),
        "approvals": [str(a) for a in value.get("approvals") or []],
    }
