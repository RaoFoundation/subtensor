"""Proxy delegation: let a low-value key sign on behalf of the coldkey.

The security model: sign ``add_proxy`` once from the coldkey (granting a scoped
``proxy_type`` to a delegate key), then keep the coldkey offline. The delegate
executes any intent with ``proxy_for=<coldkey ss58>`` (see ``Executor``), which
wraps the call in ``Proxy.proxy`` so it dispatches with the coldkey's origin.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum
from typing import Any, Optional

from .._generated import calls
from .._policy import evaluate_policy
from .._policy_catalog import POLICY_CATALOG
from ._money import UNBOUNDED, Spend
from .base import BuiltCall, Intent
from .registry import build as build_intent
from .registry import register

# Variants of the runtime's ProxyType enum (subtensor/common/src/lib.rs).
PROXY_TYPES = tuple(POLICY_CATALOG["transaction"]["proxy_types"])


ProxyTypeChoice = Enum("ProxyTypeChoice", [(name, name) for name in PROXY_TYPES], type=str)


def check_proxy_type(proxy_type: str) -> str:
    try:
        return evaluate_policy("transaction.proxy_type", {"proxy_type": proxy_type})
    except ValueError as error:
        raise ValueError(
            f"unknown proxy type {proxy_type!r}; expected one of: {', '.join(PROXY_TYPES)}"
        ) from error


# Proxy types whose calls are hotkey-signed (weights, serving, commitments, EVM
# association), so the real account is the validator hotkey, not the coldkey. A
# coldkey grant of these types could dispatch nothing useful.
HOTKEY_PROXY_TYPES = ("Validate", "Weights")


def proxy_grant_signer(proxy_type: str) -> str:
    """Key that signs add/remove for ``proxy_type``: the hotkey for hotkey-scoped types."""
    from .._policy import evaluate_policy

    return evaluate_policy(
        "transaction.intent_metadata", {"op": "add_proxy", "args": {"proxy_type": proxy_type}}
    )["signer"]


PROXY_TYPE_HELP = (
    "Scope of calls the delegation covers. One of: "
    + ", ".join(PROXY_TYPES)
    + ". Triumvirate, Senate, Governance, RootWeights and GammaSpend are deprecated on "
    "the current runtime: they deny all calls, so a proxy of those types can "
    "dispatch nothing. Prefer the narrowest type that covers your use; Any "
    "can do everything the account can, including transfers."
)

DELAY_HELP = (
    "Announcement delay in blocks: the delegate must announce each call and wait "
    "this long before executing it, giving you time to veto. 0 executes immediately."
)


@register
@dataclass
class AddProxy(Intent):
    """Authorize a delegate key to sign calls on this account's behalf.

    The foundation of the keep-the-coldkey-offline setup: sign this once from
    the coldkey, then let the delegate submit day-to-day calls with
    ``proxy_for=<this account>``. The chain reserves a small deposit from the
    signer per delegation (returned on removal). The delegate can act within
    ``proxy_type`` immediately (or after announcing, if ``delay`` > 0) — grant
    only to keys you control or fully trust. ``Validate`` and ``Weights`` cover
    hotkey-signed calls, so by default the wallet's hotkey signs those grants
    and must hold the deposit and fee. Set ``from_hotkey=False`` to grant from
    the coldkey or a proxied account instead (for example, to preserve a pure
    account's existing grants). ``from_hotkey=True`` selects the hotkey for
    any proxy type.
    """

    op = "add_proxy"
    signer = "coldkey"
    wraps = (("Proxy", "add_proxy"),)

    delegate_ss58: str = field(
        metadata={"help": "Key that will be allowed to sign for this account."}
    )
    proxy_type: str = field(default="Staking", metadata={"help": PROXY_TYPE_HELP})
    delay: int = field(default=0, metadata={"help": DELAY_HELP})
    from_hotkey: Optional[bool] = field(
        default=None,
        metadata={
            "help": "Signing origin: true selects the hotkey; false selects the coldkey "
            "or proxied account. Omit to use the hotkey for Validate/Weights and "
            "the coldkey for other proxy types."
        },
    )

    def __post_init__(self):
        check_proxy_type(self.proxy_type)
        # Instance attribute shadowing the ClassVar default.
        from .._policy import evaluate_policy

        self.signer = evaluate_policy(
            "transaction.intent_metadata",
            {
                "op": self.op,
                "args": {"proxy_type": self.proxy_type, "from_hotkey": self.from_hotkey},
            },
        )["signer"]

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        return f"add {self.proxy_type} proxy {self.delegate_ss58} (delay {self.delay})"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        out = ["reserves a proxy deposit from the signer (returned on removal)"]
        if self.proxy_type == "Any":
            out.append(
                "an Any proxy can do everything this account can, including transfers; "
                "prefer a narrower proxy type"
            )
        if self.signer == "hotkey":
            out.append(
                f"{self.proxy_type} acts for the hotkey: the hotkey signs this grant "
                "and needs free TAO for the deposit and fee"
            )
        return out


@register
@dataclass
class RemoveProxy(Intent):
    """Revoke one proxy delegation.

    The (delegate, proxy_type, delay) triple must match the original
    ``add_proxy`` exactly — a mismatch fails with NotFound rather than removing
    a different delegation. The proxy deposit reserved at add time is returned
    to the signer. ``Validate`` and ``Weights`` grants are revoked by the
    hotkey that granted them. Check current delegations with
    ``btcli query proxies``.
    """

    op = "remove_proxy"
    signer = "coldkey"
    wraps = (("Proxy", "remove_proxy"),)

    delegate_ss58: str = field(metadata={"help": "Delegate whose authorization to revoke."})
    proxy_type: str = field(
        default="Staking",
        metadata={"help": "Type the delegation was granted with (must match exactly)."},
    )
    delay: int = field(
        default=0,
        metadata={"help": "Delay the delegation was granted with (must match exactly)."},
    )

    def __post_init__(self):
        check_proxy_type(self.proxy_type)
        self.signer = proxy_grant_signer(self.proxy_type)

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        return f"remove {self.proxy_type} proxy {self.delegate_ss58} (delay {self.delay})"


@register
@dataclass
class RemoveProxies(Intent):
    """Revoke every proxy delegation for the signing account at once.

    A cleanup/panic switch: all delegates lose access in one call and all proxy
    deposits are returned. Careful if this account spawned pure proxies — they
    are controlled *through* delegations, so removing everything can strand them
    permanently (there is no key to recover a pure proxy with). ``Validate`` and
    ``Weights`` grants are keyed by the hotkey, so revoking those needs a second
    call with ``from_hotkey`` set.
    """

    op = "remove_proxies"
    signer = "coldkey"
    wraps = (("Proxy", "remove_proxies"),)

    from_hotkey: bool = field(
        default=False,
        metadata={"help": "Sign with the hotkey to revoke its Validate/Weights grants."},
    )

    def __post_init__(self):
        # Instance attribute shadowing the ClassVar default.
        self.signer = "hotkey" if self.from_hotkey else "coldkey"

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        return f"remove ALL proxies for the {self.signer}"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return ["revokes every delegate at once; pure-proxy accounts would become inaccessible"]


@register
@dataclass
class CreatePureProxy(Intent):
    """Create a pure proxy: a fresh keyless account controlled via delegation.

    The chain derives a new address from the signer, ``proxy_type``, ``index``,
    and the creation block. Nobody holds its private key — the spawner controls
    it purely through the proxy relationship, which makes it useful as a
    disposable or role-scoped account (e.g. a Staking-only treasury). Record the
    creation block and extrinsic index (shown in the result): ``kill_pure_proxy``
    needs them to close the account later. Losing the spawner key means losing
    the pure proxy and anything it holds.
    """

    op = "create_pure_proxy"
    signer = "coldkey"
    wraps = (
        ("Proxy", "create_pure"),
        ("Proxy", "create_protected_pure"),
        ("Proxy", "create_safe_pure"),
    )

    proxy_type: str = field(default="Staking", metadata={"help": PROXY_TYPE_HELP})
    delay: int = field(default=0, metadata={"help": DELAY_HELP})
    index: int = field(
        default=0,
        metadata={
            "help": "Disambiguator so one signer can create several pure proxies in "
            "one block; also part of the derived address. Keep 0 unless batching."
        },
    )
    account_mode: Optional[str] = field(
        default=None,
        metadata={"help": "Account derivation: legacy or safe; MS wallets default to safe."},
    )

    def __post_init__(self):
        check_proxy_type(self.proxy_type)

    def requires_build_for_policy(self) -> bool:
        return True

    async def build(self, substrate, wallet: Any):
        from ..account_mode import warn_legacy_mldsa
        from ..hashed import is_pq_required, quote_hashed_registration_deposit
        from ..signing import public_view

        payer = self.coldkey_address(wallet)
        from .._policy import evaluate_policy

        selected = evaluate_policy(
            "transaction.pure_proxy",
            {
                "op": self.op,
                "mode": self.account_mode or getattr(wallet, "account_mode", None),
                "crypto_type": public_view(wallet, "coldkey").crypto_type,
                "index": self.index,
            },
        )
        mode = selected["mode"]
        if mode == "safe":
            call = await substrate.compose(
                calls.Call(
                    "Proxy",
                    selected["call"],
                    {"proxy_type": self.proxy_type, "delay": self.delay, "index": self.index},
                )
            )
            return BuiltCall(call, {"pure_proxy_account_mode": "safe"})
        warn_legacy_mldsa("legacy", public_view(wallet, "coldkey"), composite="pure proxy")
        protected = await is_pq_required(substrate, payer)
        call = await substrate.compose(
            calls.Call(
                "Proxy",
                evaluate_policy(
                    "transaction.pure_proxy",
                    {"op": self.op, "mode": mode, "index": self.index, "pq_required": protected},
                )["call"],
                {"proxy_type": self.proxy_type, "delay": self.delay, "index": self.index},
            )
        )
        if not protected:
            return call
        quote = await quote_hashed_registration_deposit(substrate, "DerivedRegistrationDeposit")
        deposit = quote.amount_rao
        if quote.configurable:
            guard = await substrate.compose(
                calls.Call("HashedAccounts", "check_registration_deposit", {"max_deposit": deposit})
            )
            call = await substrate.compose(calls.Utility.batch_all(calls=[guard, call]))
        proxy_deposit = 0
        for name in ("ProxyDepositBase", "ProxyDepositFactor"):
            value = await substrate.constant("Proxy", name)
            if value is None:
                raise ValueError("could not quote refundable pure-proxy deposit")
            proxy_deposit += int(value)
        return BuiltCall(
            call,
            {
                "protected_pure_registration_deposit_rao": int(deposit),
                "pure_proxy_deposit_rao": proxy_deposit,
                "pure_proxy_reserves": {payer: int(deposit) + proxy_deposit},
            },
        )

    def summary(self) -> str:
        return f"create pure {self.proxy_type} proxy (index {self.index}, delay {self.delay})"


@register
@dataclass
class KillPureProxy(Intent):
    """Close a pure proxy account and return its reserved deposit.

    Must be signed *by the pure proxy itself* (i.e. dispatched through it with
    ``proxy_for=<pure proxy>``), and the parameters must reproduce the exact
    creation: spawner, type, index, plus the block height and extrinsic index
    of the ``create_pure_proxy`` call. Irreversible — any funds left in the
    account become permanently inaccessible, so empty it first.
    """

    op = "kill_pure_proxy"
    signer = "coldkey"
    wraps = (("Proxy", "kill_pure"), ("Proxy", "kill_safe_pure"))

    spawner_ss58: str = field(metadata={"help": "Account that originally created the pure proxy."})
    proxy_type: str = field(
        default="Staking",
        metadata={"help": "Type the pure proxy was created with (must match exactly)."},
    )
    index: int = field(
        default=0, metadata={"help": "Index the pure proxy was created with (must match exactly)."}
    )
    height: int = field(
        default=0, metadata={"help": "Block number of the creating create_pure_proxy call."}
    )
    ext_index: int = field(
        default=0,
        metadata={"help": "Extrinsic index of the creating call within that block."},
    )
    account_mode: str = field(
        default="legacy", metadata={"help": "Derivation mode used when the pure proxy was created."}
    )

    def __post_init__(self):
        check_proxy_type(self.proxy_type)

    async def build(self, substrate, wallet: Any):

        from .._policy import evaluate_policy

        function = evaluate_policy(
            "transaction.pure_proxy",
            {"op": self.op, "mode": self.account_mode, "index": self.index},
        )["call"]
        return await substrate.compose(
            calls.Call(
                "Proxy",
                function,
                dict(
                    spawner=self.spawner_ss58,
                    proxy_type=self.proxy_type,
                    index=self.index,
                    height=self.height,
                    ext_index=self.ext_index,
                ),
            )
        )

    def summary(self) -> str:
        return f"kill pure proxy index {self.index} for {self.spawner_ss58}"


@register
@dataclass
class AnnounceProxyCall(Intent):
    """Commit the hash of a future proxy call (delayed-proxy announce step).

    A delegate whose grant has ``delay`` > 0 must publish the call hash here
    and wait before ``execute_proxy_announced`` can reveal and run it. The
    chain stores only the hash; keep the plaintext locally (the CLI's
    protected-account store does this). The deposit reserved for the
    announcement is returned when the call is executed, removed, or rejected.
    """

    op = "announce_proxy_call"
    signer = "coldkey"
    wraps = (("Proxy", "announce"),)

    real_ss58: str = field(
        metadata={"help": "Account the future call will execute as (the delegation's grantor)."}
    )
    call_hash: str = field(
        metadata={
            "help": "Blake2-256 hash of the exact call bytes that will later be "
            "passed to execute_proxy_announced (0x-prefixed hex)."
        }
    )

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        short = _short_hash(self.call_hash)
        return f"announce proxy call {short} for {self.real_ss58}"

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return [
            "reserves an announcement deposit from the signer (returned on "
            "execute, remove, or reject)"
        ]


@register
@dataclass
class RemoveProxyAnnouncement(Intent):
    """Cancel one of your own pending proxy announcements (delegate path).

    Signed by the delegate that announced the call. Returns the announcement
    deposit. Prefer this over ``reject_proxy_announcement`` when the real
    account is a keyless pure proxy (it has no key to sign a reject).
    """

    op = "remove_proxy_announcement"
    signer = "coldkey"
    wraps = (("Proxy", "remove_announcement"),)

    real_ss58: str = field(
        metadata={"help": "Account the announcement targeted (the delegation's grantor)."}
    )
    call_hash: str = field(
        metadata={"help": "Hash previously passed to announce_proxy_call (0x-prefixed hex)."}
    )

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        short = _short_hash(self.call_hash)
        return f"remove announcement {short} for {self.real_ss58}"


@register
@dataclass
class RejectProxyAnnouncement(Intent):
    """Veto a delegate's pending announcement (real-account path).

    Must be signed *as the real account*. For a keyless pure proxy that means
    dispatching through a proxy relationship that can reach this call — typically
    impractical during the same delay window, which is why protected-account
    cancel uses ``remove_proxy_announcement`` (delegate path) instead.
    """

    op = "reject_proxy_announcement"
    signer = "coldkey"
    wraps = (("Proxy", "reject_announcement"),)

    delegate_ss58: str = field(metadata={"help": "Delegate that made the announcement."})
    call_hash: str = field(
        metadata={"help": "Hash previously announced by the delegate (0x-prefixed hex)."}
    )

    async def build(self, substrate, wallet: Any):
        from ._shared import simple_call

        return await simple_call(self, substrate)

    def summary(self) -> str:
        short = _short_hash(self.call_hash)
        return f"reject announcement {short} from {self.delegate_ss58}"


def _short_hash(call_hash: str) -> str:
    if len(call_hash) <= 18:
        return call_hash
    return f"{call_hash[:10]}…{call_hash[-6:]}"


def _announced_mev_policy(intent: Intent) -> tuple[bool, bool]:
    """Keep every dispatched child's shielding contract through an announcement."""
    from .batch import Batch
    from .multisig import MultisigApprove, MultisigExecute, MultisigThreshold1

    semantic = intent.semantic_intent()
    default = semantic.mev_shield_default
    required = semantic.mev_shield_required
    children = []
    if isinstance(semantic, Batch):
        children = [build_intent(spec["op"], spec) for spec in semantic.intents]
    elif isinstance(semantic, (MultisigApprove, MultisigExecute, MultisigThreshold1)):
        children = [build_intent(semantic.call["op"], semantic.call)]
    for child in children:
        child_default, child_required = _announced_mev_policy(child)
        default = default or child_default
        required = required or child_required
    return default, required


async def _announced_decoded_call(substrate, call: Any):
    """Hydrate nested SCALE calls before applying shared replay policy."""
    from ..fee_filters import _call_dict
    from ..proxy_announcements import normalize_call_semantics

    async def hydrate(value, depth=0):
        if depth > 64:
            raise ValueError("announced call nesting exceeds 64")
        decoded = _call_dict(value)
        if decoded is None:
            decoded = value
        if isinstance(decoded, dict) and len(decoded) == 1 and "call_module" not in decoded:
            module, variants = next(iter(decoded.items()))
            if isinstance(variants, dict) and len(variants) == 1:
                function, params = next(iter(variants.items()))
                if isinstance(params, dict):
                    decoded = {
                        "call_module": module,
                        "call_function": function,
                        "call_args": [{"name": key, "value": item} for key, item in params.items()],
                    }
        if not isinstance(decoded, dict):
            data = getattr(value, "data", value)
            if not isinstance(data, (bytes, bytearray, str)):
                raise ValueError("announced RuntimeCall cannot be inspected")
            decoded = await substrate.decode_scale("Call", data)
        # Call-bearing fields are decoder data adaptation, not routing policy.
        if isinstance(decoded, dict) and isinstance(decoded.get("call_args"), list):
            decoded = dict(decoded)
            args = []
            for arg in decoded["call_args"]:
                arg = dict(arg)
                if arg.get("name") in ("call", "main", "fallback") and arg.get("value") is not None:
                    arg["value"] = await hydrate(arg["value"], depth + 1)
                elif arg.get("name") == "calls" and isinstance(arg.get("value"), (list, tuple)):
                    arg["value"] = [await hydrate(child, depth + 1) for child in arg["value"]]
                args.append(arg)
            decoded["call_args"] = args
        return normalize_call_semantics(decoded)

    return await hydrate(call)


async def _announced_call_requires_direct(substrate, call: Any) -> bool:
    """Hydrate SCALE at the I/O boundary; shared core chooses safe replay routing."""
    from .._policy import evaluate_policy

    try:
        return evaluate_policy(
            "protected.requires_direct", {"call": await _announced_decoded_call(substrate, call)}
        )
    except Exception:
        return True


@register
@dataclass
class ExecuteProxyAnnounced(Intent):
    """Execute a proxy call that was announced and has passed its delay.

    The delayed-proxy flow: a delegate added with ``delay`` > 0 first announces
    the call's hash, waits out the delay (during which the real account can
    veto), then anyone may dispatch the announced call with this intent. The
    inner call is given as an intent op name plus its arguments and must hash
    to exactly what was announced. Fails if the delay has not elapsed or no
    matching announcement exists. Fee payer can be any funded account — it
    need not be the multisig that announced.
    """

    op = "execute_proxy_announced"
    signer = "coldkey"
    wraps = (("Proxy", "proxy_announced"),)

    delegate_ss58: str = field(metadata={"help": "Delegate that made the announcement."})
    real_ss58: str = field(
        metadata={"help": "Account the call executes as (the delegation's grantor)."}
    )
    inner_op: str = field(
        metadata={"help": "Intent op name of the announced call (see btcli tools for the catalog)."}
    )
    inner_args: dict = field(
        metadata={"help": "Arguments of the announced call, as a JSON object."}
    )
    force_proxy_type: Optional[str] = field(
        default=None,
        metadata={
            "help": "Require the delegation to be exactly this proxy type instead of "
            "accepting any type that covers the call."
        },
    )
    # Distinct from MultisigIntentAdapter.inner_call_data: the executor treats
    # that attribute as a multisig pin and skips ``build()``. Announced payload
    # bytes must not share the name or saved withdrawals compose to ``None``.
    announced_call_data: Optional[str] = field(
        default=None,
        repr=False,
        metadata={
            "help": "Exact SCALE bytes (0x-hex) of the announced call. Prefer this "
            "over rebuilding from inner_op/inner_args so the hash still matches "
            "after pool prices or balances move."
        },
    )
    expected_call_hash: Optional[str] = field(
        default=None,
        repr=False,
        metadata={"help": "Expected on-chain Blake2-256 commitment for the saved call bytes."},
    )
    announced_spec_version: Optional[int] = field(
        default=None,
        repr=False,
        metadata={"help": "Runtime spec version under which the saved call was composed."},
    )
    announced_call_semantics: Optional[dict] = field(
        default=None,
        repr=False,
        metadata={"help": "Decoded call recorded when the announcement was composed."},
    )

    def __post_init__(self):
        # The wrapper remains the semantic intent: returning the child from
        # semantic_intent() would make the executor build it without the
        # Proxy.proxy_announced envelope. Carry its shielding policy separately,
        # including when exact saved bytes skip rebuilding the child call.
        self._inner = build_intent(self.inner_op, self.inner_args)
        default, required = _announced_mev_policy(self._inner)
        self.__dict__.update(mev_shield_default=default, mev_shield_required=required)

    def requires_build_for_policy(self) -> bool:
        # A pinned outer multisig must still derive the batch-safety flag for
        # saved and rebuilt payloads. Saved bytes remain untouched; legacy
        # rebuilds reuse approved dynamic inputs through pinned_inputs.
        return True

    # Saved call bytes are not checked against inner_args, so policy cannot bound them.
    def spend(self) -> Spend:
        return UNBOUNDED if self.announced_call_data else self._inner.spend()

    def touches_netuids(self) -> list[int]:
        return self._inner.touches_netuids()

    def affects_all_subnets(self) -> bool:
        return bool(self.announced_call_data) or self._inner.affects_all_subnets()

    async def build(self, substrate, wallet: Any):
        from .._transport.contract import CallBytes
        from ..executor import _compose_nested_intent_call, _OriginView
        from ..receiving import account_for_read

        extras: dict = {}
        if self.announced_call_data:
            from re import fullmatch

            if fullmatch(r"0x(?:[0-9a-fA-F]{2})+", self.announced_call_data) is None:
                raise ValueError("announced_call_data must be nonempty 0x-prefixed byte hex")
            data = bytes.fromhex(self.announced_call_data.removeprefix("0x"))
            spec = await substrate.spec_version()
            inner_call = CallBytes(data=data, spec_version=spec)
            actual = "0x" + bytes(inner_call.call_hash).hex()
            if self.expected_call_hash and actual.lower() != self.expected_call_hash.lower():
                raise ValueError(
                    "saved call bytes do not match the selected announcement hash "
                    f"({actual} != {self.expected_call_hash})"
                )
            from .._policy import evaluate_policy

            try:
                decoded = await substrate.decode_scale("Call", data)
                inspected = await _announced_decoded_call(substrate, decoded)
                registrations = evaluate_policy(
                    "financial.registration.committed_calls",
                    {"call": inspected, "payer": await account_for_read(substrate, self.real_ss58)},
                )
            except Exception as error:
                raise ValueError(
                    "saved call cannot be inspected for registration; cancel and prepare again"
                ) from error
            if registrations:
                # Ordinary nested composition applies this same restriction.
                # Saved bytes must not bypass it by omitting sponsorship extras.
                raise ValueError(
                    "register the hashed recipient first using a direct sponsor wallet; "
                    "initial registration cannot be wrapped in announced proxy"
                )
            if self.announced_spec_version is not None and spec != self.announced_spec_version:
                if self.announced_call_semantics is None:
                    raise ValueError(
                        "runtime changed since this call was announced and the saved row "
                        "has no original decoded semantics; cancel and re-announce it"
                    )
                from ..proxy_announcements import normalize_call_semantics

                current_semantics = normalize_call_semantics(decoded)
                if current_semantics != self.announced_call_semantics:
                    raise ValueError(
                        "runtime metadata now decodes the announced bytes differently; "
                        "cancel and re-announce the operation"
                    )
            from .._saved_call import bind_saved_intent

            origin = _OriginView(await account_for_read(substrate, self.real_ss58), wallet=wallet)
            extras = await bind_saved_intent(
                substrate,
                build_intent(self.inner_op, self.inner_args),
                origin,
                inspected,
                data,
                wrapper="announced proxy",
            )
        else:
            origin = _OriginView(await account_for_read(substrate, self.real_ss58))
            origin._wallet = getattr(wallet, "_wallet", wallet)
            inner_call, extras = await _compose_nested_intent_call(
                substrate,
                self._inner,
                origin,
                wrapper="announced proxy",
            )
        if await _announced_call_requires_direct(substrate, inner_call):
            extras["requires_direct_submission"] = True
        composed = await substrate.compose(
            calls.Proxy.proxy_announced(
                delegate=self.delegate_ss58,
                real=self.real_ss58,
                force_proxy_type=self.force_proxy_type,
                call=inner_call,
            )
        )
        return BuiltCall(composed, extras) if extras else composed

    def summary(self) -> str:
        return f"execute announced {self.inner_op} as {self.real_ss58} via {self.delegate_ss58}"


async def compose_announceable_call(substrate, intent: Any, real_ss58: str, wallet: Any):
    """Build the exact inner call bytes (and hash) that announce / proxy_announced share.

    Returns ``(call, call_hash_hex, extras)`` where ``call_hash_hex`` is
    ``0x``-prefixed Blake2-256 of the call bytes.
    """
    from ..executor import _compose_nested_intent_call, _OriginView
    from ..receiving import account_for_read

    origin = _OriginView(await account_for_read(substrate, real_ss58), wallet=wallet)
    call, extras = await _compose_nested_intent_call(
        substrate, intent, origin, wrapper="announced proxy"
    )
    composed = call if hasattr(call, "call_hash") else await substrate.compose(call)
    call_hash = "0x" + bytes(composed.call_hash).hex()
    return composed, call_hash, extras
