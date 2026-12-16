"""Multisig: dispatch a call from a shared-custody composite account.

A multisig account is a deterministic address derived from a set of signatories
and a threshold; a call runs from it once ``threshold`` of them approve. The flow:

  1. the first signer calls ``multisig_execute`` (or ``multisig_approve``) with
     ``timepoint=None`` to open the operation;
  2. other signers ``multisig_approve`` with the opening ``timepoint`` (from the
     ``multisig`` read) until ``threshold - 1`` approvals exist;
  3. the final signer calls ``multisig_execute`` with the ``timepoint`` and the
     full inner call, which runs it.

Persist the opening result's ``multisig_call_data``, ``multisig_call_hash``, and
``multisig_call_spec_version``. Pass them as ``call_data``, ``call_hash``, and
``call_spec_version`` on later approvals/execution, together with the original
intent. These retain approved prices and amounts while checking current funding
and recipient guards. A timepoint without saved bytes is accepted only when
recomposition still matches its pending commitment.

For a 1-of-N multisig, ``multisig_threshold_1`` dispatches immediately. The inner
call is given as ``{"op": <intent op>, ...args}`` (like a batch child), and its
args must be fully explicit — it dispatches as the multisig account, not the
signer's wallet.
"""

from __future__ import annotations

import contextlib
from dataclasses import dataclass, field, replace
from typing import Any, Optional

from .._transport.contract import CallBytes
from ..account_mode import multisig_call, warn_legacy_mldsa
from ..multisig import check_multisig_funds, merge_approval_metadata, multisig_opening_shortfall
from ..receiving import parse_recipient
from ..signing import public_view
from ..sp_core import ss58_decode, ss58_encode
from ._money import Spend
from .base import BuiltCall, Intent, IntentPreflight
from .registry import build as build_intent
from .registry import register


def _sorted_signatories(signatories: list) -> list:
    """Normalize member identities, deduplicate and sort by raw account id.

    Members are identities, not payment destinations: validate receiving
    descriptors, then use canonical SS58 for derivation and SCALE encoding.
    Different address spellings must not count as additional signatories.
    """
    from .._policy import evaluate_policy

    accounts = [bytes(ss58_decode(parse_recipient(s).account)) for s in signatories]
    result = evaluate_policy(
        "transaction.multisig_members",
        {
            "members": accounts,
            "threshold": 1,
            "minimum_threshold": 1,
            "deduplicate": True,
            "others_only": True,
        },
    )
    return [ss58_encode(accounts[index], 42) for index in result["indices"]]


def _validate_multisig(threshold: int, other_signatories: list, signer_ss58: str) -> None:
    """Reject parameters the chain would refuse, before composing anything."""
    from .._policy import evaluate_policy

    evaluate_policy(
        "transaction.multisig_members",
        {
            "members": [bytes(ss58_decode(parse_recipient(s).account)) for s in other_signatories],
            "threshold": threshold,
            "minimum_threshold": 2,
            "others_only": True,
            "deduplicate": True,
            "signer": bytes(ss58_decode(signer_ss58)),
        },
    )


def _account_view(
    substrate,
    signer_ss58: str,
    threshold: int,
    other_signatories: list,
    *,
    wallet: Any,
    account_mode="legacy",
):
    """The derived multisig account, shaped like a bare signer.

    The inner call dispatches with the multisig account as its origin, so its
    build must see that account — not the approving member's wallet — for
    origin-derived lookups (hotkey/coldkey address defaults, registration and
    balance preflights). Retain the original wallet context separately so
    recipient discovery can still read local public companion files.
    """
    from ..executor import _OriginView

    warn_legacy_mldsa(account_mode, public_view(wallet, "coldkey"))
    account = substrate.multisig_account(
        [signer_ss58, *_sorted_signatories(other_signatories)], threshold, account_mode=account_mode
    )
    view = _OriginView(account.ss58_address)
    view.account_mode = account_mode
    view._wallet = getattr(wallet, "_wallet", wallet)
    return view


async def _compose_inner(substrate, view: Any, inner: Intent | dict):
    """Build the inner call (like a batch child).

    ``view`` is the multisig account view (see ``_account_view``), so the inner
    intent's signer-derived defaults resolve to the account that dispatches it.
    """
    from ..executor import _compose_nested_intent_call

    if isinstance(inner, dict):
        inner = _inner_intent(inner)
    # Use the same recipient preparation and origin wrappers as a direct
    # intent. Calling build alone leaves tao_ addresses in AccountId fields
    # and skips the registration checks that must run inside the multisig.
    return await _compose_nested_intent_call(substrate, inner, view, wrapper="multisig")


async def _committed_inner(substrate, view, dispatch):
    """Retain approved dynamic inputs and verify the complete guarded call."""
    from .._pinned import pinned_inputs
    from .._policy import evaluate_policy

    saved = bytes.fromhex(dispatch.call_data.removeprefix("0x")) if dispatch.call_data else None
    spec = await substrate.spec_version() if dispatch.call_spec_version is not None else None
    if spec is not None and int(spec) != int(dispatch.call_spec_version):
        raise ValueError("runtime changed since multisig approval; verify the original call")
    with pinned_inputs(substrate, saved) if saved is not None else contextlib.nullcontext():
        inner, extras = await _compose_inner(substrate, view, dispatch._inner)
    if saved is not None and bytes(inner.data) != saved:
        raise ValueError(
            "saved multisig call_data differs from the verified intent and recipient guards"
        )
    pending = None
    if dispatch.timepoint is not None:
        pending = await substrate.query(
            "Multisig", "Multisigs", [view.ss58_address, bytes(inner.call_hash)]
        )
    evaluate_policy(
        "transaction.multisig_commitment",
        {
            "actual_hash": bytes(inner.call_hash),
            "expected_hash": dispatch.call_hash,
            "timepoint": dispatch.timepoint,
            "pending": pending,
        },
    )
    return inner, extras


def _timepoint(value: Optional[dict]):
    """Normalize a timepoint dict to the chain's ``{height, index}`` (or None)."""
    if value is None:
        return None
    return {"height": int(value["height"]), "index": int(value["index"])}


def _call_bytes_hex(value: Any) -> str:
    """0x-hex of a composed call's SCALE bytes (a CallBytes or raw bytes)."""
    raw = getattr(value, "data", value)  # CallBytes keeps its bytes in .data
    if isinstance(raw, (bytes, bytearray)):
        return "0x" + bytes(raw).hex()
    text = str(value)
    return text if text.startswith("0x") else "0x" + text


def _inner_call_extras(inner) -> dict:
    """The inner call's coordinates, surfaced into the execution result.

    The CLI's co-signer followup needs the hash (to look up the pending op)
    and the encoded bytes (so any signer can verify or replay the call without
    this machine's cache).
    """
    return {
        "multisig_call_hash": "0x" + bytes(inner.call_hash).hex(),
        "multisig_call_data": _call_bytes_hex(inner.data),
        **(
            {"multisig_call_spec_version": inner.spec_version}
            if getattr(inner, "spec_version", None) is not None
            else {}
        ),
    }


async def _pending_timepoint(substrate, dispatch, wallet: Any, inner):
    """Resolve a saved multisig's timepoint from the final inner call hash."""
    if dispatch.timepoint is not None:
        return dispatch.timepoint

    signer = public_view(wallet, "coldkey").ss58_address
    signatories = [signer, *_sorted_signatories(dispatch.other_signatories)]
    account = substrate.multisig_account(
        signatories, dispatch.threshold, account_mode=dispatch.account_mode
    )
    call_hash = bytes(inner.call_hash)
    pending = await substrate.query("Multisig", "Multisigs", [account.ss58_address, call_hash])
    if pending is None:
        pending = await substrate.query(
            "Multisig", "Multisigs", [account.ss58_address, "0x" + call_hash.hex()]
        )
    if pending is None:
        return None
    if signer in {str(approval) for approval in pending.get("approvals") or []}:
        raise ValueError(
            f"this signatory already approved pending call 0x{call_hash.hex()}; "
            "wait for another member, or cancel the operation"
        )
    when = pending.get("when") or {}
    return {"height": int(when.get("height", 0)), "index": int(when.get("index", 0))}


THRESHOLD_HELP = (
    "Number of approvals required to execute, counting the signer. Together with "
    "the full signatory set it identifies the multisig account, so it must match "
    "on every approval."
)

OTHER_SIGNATORIES_HELP = (
    "The other members of the multisig (every signatory except the signer), as a "
    "JSON list of addresses. The same set must be given on every approval; order "
    "does not matter (sorted automatically)."
)

CALL_HELP = (
    "The inner call to dispatch from the multisig account, as a JSON object "
    '{"op": <intent name>, ...args}. All approvals must describe the identical '
    "call — it is matched by hash. Its arguments must be fully explicit, since it "
    "runs as the multisig account, not the signer's wallet."
)

TIMEPOINT_HELP = (
    "Block height and extrinsic index of the approval that opened the operation, "
    'as a JSON object {"height": ..., "index": ...}. Omit on the first approval; '
    "required on every later one (read it with the multisig query)."
)


def _inner_intent(call: dict) -> Intent:
    if not call.get("op"):
        raise ValueError("multisig 'call' needs an 'op' key")
    return build_intent(call["op"], call)


class _MultisigCall:
    """Policy sees the wrapped call, which spends from the multisig, not the signer."""

    _inner: Intent

    def requires_build_for_policy(self) -> bool:
        return self._inner.requires_build_for_policy()

    def spend(self) -> Spend:
        return self._inner.spend()

    def origin_spend(self) -> Spend:
        return None

    def touches_netuids(self) -> list[int]:
        return self._inner.touches_netuids()

    def affects_all_subnets(self) -> bool:
        return self._inner.affects_all_subnets()


@register
@dataclass
class MultisigThreshold1(_MultisigCall, Intent):
    """Dispatch a 1-of-N multisig call immediately (single approval).

    For multisig accounts with threshold 1, where any single member may act
    alone: the call executes in this same extrinsic, with no approval round,
    no timepoint, and no deposit. The multisig account is derived from the
    signer plus ``other_signatories``, so the full member set must still be
    supplied even though nobody else signs. For thresholds above 1 use
    ``multisig_execute`` / ``multisig_approve`` instead.
    """

    op = "multisig_threshold_1"
    signer = "coldkey"
    wraps = (
        ("Multisig", "as_multi_threshold_1"),
        ("Multisig", "as_multi_threshold_1_safe"),
    )

    other_signatories: list = field(metadata={"help": OTHER_SIGNATORIES_HELP})
    call: dict = field(metadata={"help": CALL_HELP})
    account_mode: str = field(
        default="legacy",
        kw_only=True,
        metadata={"help": "Account derivation mode: legacy or safe; must match every approval."},
    )

    def __post_init__(self):
        self._inner = _inner_intent(self.call)
        if self._inner.mev_shield_required:
            self.mev_shield_default = self.mev_shield_required = True

    async def build(self, substrate, wallet: Any):
        view = _account_view(
            substrate,
            self.coldkey_address(wallet),
            1,
            self.other_signatories,
            wallet=wallet,
            account_mode=self.account_mode,
        )
        inner, extras = await _compose_inner(substrate, view, self._inner)
        composed = await self._build_with_inner(substrate, wallet, inner)
        return BuiltCall(composed, extras) if extras else composed

    async def _build_with_inner(self, substrate, wallet: Any, inner):
        return await substrate.compose(
            multisig_call(
                "as_multi_threshold_1",
                account_mode=self.account_mode,
                other_signatories=_sorted_signatories(self.other_signatories),
                call=inner,
            )
        )

    def summary(self) -> str:
        return f"multisig (1-of-N) dispatch {self.call.get('op')}"


@register
@dataclass
class MultisigExecute(_MultisigCall, Intent):
    """Approve and, if the threshold is met, execute a multisig call (final approval).

    Sends the full inner call along with an approval. If this is the first
    approval (omit ``timepoint``), it opens the operation and reserves a
    deposit from the signer, returned when the operation completes or is
    cancelled. If it is the final approval — bringing the count to
    ``threshold`` — the inner call executes as the multisig account in the
    same extrinsic. Intermediate signers can use the cheaper
    ``multisig_approve`` (hash only), but whoever approves last must use this
    intent so the chain has the call to run. Every approval must repeat the
    same threshold, signatory set, and call; later approvals must also pass
    the opening ``timepoint`` or they will not match the pending operation.
    """

    op = "multisig_execute"
    signer = "coldkey"
    wraps = (
        ("Multisig", "as_multi"),
        ("Multisig", "as_multi_safe"),
    )

    threshold: int = field(metadata={"help": THRESHOLD_HELP})
    other_signatories: list = field(metadata={"help": OTHER_SIGNATORIES_HELP})
    call: dict = field(metadata={"help": CALL_HELP})
    account_mode: str = field(
        default="legacy",
        kw_only=True,
        metadata={"help": "Account derivation mode: legacy or safe; must match every approval."},
    )
    timepoint: Optional[dict] = field(default=None, metadata={"help": TIMEPOINT_HELP})

    call_data: Optional[str] = field(
        default=None,
        kw_only=True,
        metadata={
            "help": "Original prepared SCALE call bytes from multisig_call_data; "
            "reuse for every later approval."
        },
    )
    call_hash: Optional[str] = field(
        default=None,
        kw_only=True,
        metadata={"help": "Original prepared call hash; reject any change before signing."},
    )
    call_spec_version: Optional[int] = field(
        default=None,
        kw_only=True,
        metadata={"help": "Runtime spec version used to prepare the original call bytes."},
    )

    def __post_init__(self):
        self._inner = _inner_intent(self.call)
        if self._inner.mev_shield_required:
            self.mev_shield_default = self.mev_shield_required = True

    def requires_build_for_policy(self) -> bool:
        return build_intent(self.call["op"], self.call).requires_build_for_policy()

    async def build(self, substrate, wallet: Any):
        view = _account_view(
            substrate,
            self.coldkey_address(wallet),
            self.threshold,
            self.other_signatories,
            wallet=wallet,
            account_mode=self.account_mode,
        )
        inner, extras = await _committed_inner(substrate, view, self)
        built = await self._build_with_inner(substrate, wallet, inner)
        return BuiltCall(built.call, merge_approval_metadata(extras, built.extras))

    async def _build_with_inner(self, substrate, wallet: Any, inner):
        _validate_multisig(self.threshold, self.other_signatories, self.coldkey_address(wallet))
        view = public_view(wallet, "coldkey")
        max_weight = await substrate.estimate_weight(inner, view)
        composed = await substrate.compose(
            multisig_call(
                "as_multi",
                account_mode=self.account_mode,
                threshold=self.threshold,
                other_signatories=_sorted_signatories(self.other_signatories),
                maybe_timepoint=_timepoint(self.timepoint),
                call=inner,
                max_weight=max_weight,
            )
        )
        # The approval origin reserves the opening deposit. The executor
        # combines this obligation with fees paid by the actual outer signer,
        # which can differ when a proxy dispatches this call.
        await check_multisig_funds(
            substrate,
            signer_ss58=view.ss58_address,
            threshold=self.threshold,
            opening=self.timepoint is None,
            signer_label=getattr(wallet, "name", None),
        )
        return BuiltCall(
            composed,
            {
                **_inner_call_extras(inner),
                "multisig_defers_inner": self.timepoint is None,
                "multisig_approvals": [
                    {
                        "payer": view.ss58_address,
                        "threshold": self.threshold,
                        "opening": self.timepoint is None,
                    }
                ],
            },
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.timepoint is not None:
            return []
        warning = await multisig_opening_shortfall(
            substrate, signer_ss58=signer_address, threshold=self.threshold
        )
        return [warning] if warning else []

    def summary(self) -> str:
        return (
            f"multisig {self.threshold}-of-{len(self.other_signatories) + 1} "
            f"execute {self.call.get('op')}"
        )


@dataclass
class MultisigIntentAdapter(Intent):
    """Keep an inner intent's safety contract while dispatching it by multisig.

    Saved-multisig CLI wallets turn a regular coldkey intent into one of the
    concrete multisig intents above. The executor composes the semantic call's
    sudo and proxy layers first; this adapter adds only the outer multisig layer.
    ``semantic`` remains authoritative for policy and execution semantics. This
    adapter is internal and deliberately unregistered: it is execution state,
    not a separate operation exposed by the SDK.
    """

    op = "multisig_execute"
    signer = "coldkey"

    dispatch: MultisigExecute | MultisigThreshold1 = field(repr=False)
    semantic: Intent = field(repr=False)
    # Exact inner call bytes (0x-hex SCALE) from a prior approval. When set,
    # ``wrap_call`` approves these bytes instead of the freshly built semantic
    # call: rebuilds are not always byte-stable (timelock-encrypted weight
    # commits embed fresh randomness), and approvals only chain when every
    # round hashes identically — a drifted hash would silently open a second
    # operation.
    inner_call_data: Optional[str] = field(default=None, repr=False)

    @property
    def threshold(self) -> int:
        return int(getattr(self.dispatch, "threshold", 1))

    @property
    def account_mode(self) -> str:
        return self.dispatch.account_mode

    @property
    def other_signatories(self) -> list:
        return self.dispatch.other_signatories

    async def build(self, substrate, wallet: Any):
        return await self.dispatch.build(substrate, wallet)

    def origin_view(self, substrate, wallet: Any):
        return _account_view(
            substrate,
            self.coldkey_address(wallet),
            self.threshold,
            self.other_signatories,
            wallet=wallet,
            account_mode=self.account_mode,
        )

    async def wrap_call(self, substrate, wallet: Any, call):
        if self.inner_call_data:
            data = bytes.fromhex(self.inner_call_data.removeprefix("0x"))
            spec = getattr(call, "spec_version", None)
            if spec is None:
                spec = await substrate.spec_version()
            call = CallBytes(data=data, spec_version=spec)
        dispatch = self.dispatch
        if isinstance(dispatch, MultisigExecute):
            dispatch = replace(
                dispatch,
                timepoint=await _pending_timepoint(substrate, dispatch, wallet, call),
            )
            self.dispatch = dispatch
        return await dispatch._build_with_inner(substrate, wallet, call)

    def summary(self) -> str:
        """The approval line plus what the inner call actually does.

        The dispatch summary alone names only the inner op ("multisig 2-of-3
        execute move_stake"), which is not enough to review before signing —
        the amounts and keys live in the semantic intent's summary.
        """
        outer = self.dispatch.summary()
        op = self.semantic.op
        if op and outer.endswith(f" {op}"):
            outer = outer[: -(len(op) + 1)]
        return f"{outer}: {self.semantic.summary()}"

    async def effects(self, substrate, signer_address: str) -> list[str]:
        inner = await self.semantic.effects(substrate, signer_address)
        outer = await self.dispatch.effects(substrate, signer_address)
        return [*inner, *outer]

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        return [
            *await self.dispatch.warnings(substrate, signer_address),
            *await self.semantic.warnings(substrate, signer_address),
        ]

    async def blocks(self, substrate, signer_address: str) -> list[str]:
        return await self.semantic.blocks(substrate, signer_address)

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        from ..hashed import prepare_recipient_intent

        # The semantic call reads state owned by the multisig (or by the
        # proxied account), while the outer approval deposit and fee belong to
        # the member who signs this extrinsic.
        prepared, recipients = await prepare_recipient_intent(substrate, self.semantic)
        semantic = await prepared.preflight(substrate, dispatch_origin, fee_payer, call=call)
        for recipient in recipients.values():
            semantic.effects = [
                effect.replace(recipient.account, recipient.address) for effect in semantic.effects
            ]
        dispatch = await self.dispatch.preflight(substrate, fee_payer, fee_payer, call=call)
        return IntentPreflight(
            effects=[*semantic.effects, *dispatch.effects],
            warnings=[*dispatch.warnings, *semantic.warnings],
            blocks=[*dispatch.blocks, *semantic.blocks],
            required_free=semantic.required_free,
            available_free=semantic.available_free,
            estimated_fee=semantic.estimated_fee,
            facts=[*semantic.facts, *dispatch.facts],
            facts_title=semantic.facts_title,
        )

    def spend(self):
        return self.semantic.spend()

    def touches_netuids(self) -> list[int]:
        return self.semantic.touches_netuids()

    def affects_all_subnets(self) -> bool:
        return self.semantic.affects_all_subnets()

    def semantic_intent(self) -> Intent:
        return self.semantic

    def to_dict(self) -> dict[str, Any]:
        return self.dispatch.to_dict()


class MultisigThreshold1IntentAdapter(MultisigIntentAdapter):
    """Safety-preserving adapter for immediate 1-of-N dispatch."""

    op = "multisig_threshold_1"


@register
@dataclass
class MultisigApprove(_MultisigCall, Intent):
    """Register approval for a multisig call (non-final approvals).

    Records the signer's approval for a pending multisig operation without
    dispatching anything. The *opening* approval (omit ``timepoint``; reserves
    a deposit from the signer) embeds the full call in the extrinsic, so every
    co-signer can recover the call — and a ready-to-run command — straight
    from ``multisig pending``, with no out-of-band call data. Intermediate
    approvals (pass the opening ``timepoint``) go up hash-only, which stays
    cheap even for huge calls like a runtime-upgrade blob. It never executes —
    once ``threshold - 1`` approvals exist, the last signatory must send
    ``multisig_execute`` with the full call. Approving twice from the same
    signer, or with a mismatched timepoint, threshold, or signatory set, fails.
    """

    op = "multisig_approve"
    signer = "coldkey"
    wraps = (
        ("Multisig", "as_multi"),
        ("Multisig", "as_multi_safe"),
        ("Multisig", "approve_as_multi"),
        ("Multisig", "approve_as_multi_safe"),
    )

    threshold: int = field(metadata={"help": THRESHOLD_HELP})
    other_signatories: list = field(metadata={"help": OTHER_SIGNATORIES_HELP})
    call: dict = field(metadata={"help": CALL_HELP})
    account_mode: str = field(
        default="legacy",
        kw_only=True,
        metadata={"help": "Account derivation mode: legacy or safe; must match every approval."},
    )
    timepoint: Optional[dict] = field(default=None, metadata={"help": TIMEPOINT_HELP})

    call_data: Optional[str] = field(
        default=None,
        kw_only=True,
        metadata={
            "help": "Original prepared SCALE call bytes from multisig_call_data; "
            "reuse for every later approval."
        },
    )
    call_hash: Optional[str] = field(
        default=None,
        kw_only=True,
        metadata={"help": "Original prepared call hash; reject any change before signing."},
    )
    call_spec_version: Optional[int] = field(
        default=None,
        kw_only=True,
        metadata={"help": "Runtime spec version used to prepare the original call bytes."},
    )

    def __post_init__(self):
        self._inner = _inner_intent(self.call)
        if self.timepoint is None and self._inner.mev_shield_required:
            self.mev_shield_default = self.mev_shield_required = True

    async def build(self, substrate, wallet: Any):
        _validate_multisig(self.threshold, self.other_signatories, self.coldkey_address(wallet))
        # This intent records approval without dispatching the inner call.
        inner, _ = await _committed_inner(
            substrate,
            _account_view(
                substrate,
                self.coldkey_address(wallet),
                self.threshold,
                self.other_signatories,
                wallet=wallet,
                account_mode=self.account_mode,
            ),
            self,
        )
        view = public_view(wallet, "coldkey")
        max_weight = await substrate.estimate_weight(inner, view)
        if self.timepoint is None:
            # Opening approval: as_multi with the call embedded. With one
            # approval the threshold (>= 2) cannot be met, so nothing executes;
            # the call bytes land in the opening extrinsic where co-signers'
            # `multisig pending` recovers them from the timepoint. The opener
            # pays the call's length fee once; later approvals are hash-only.
            composed = await substrate.compose(
                multisig_call(
                    "as_multi",
                    account_mode=self.account_mode,
                    threshold=self.threshold,
                    other_signatories=_sorted_signatories(self.other_signatories),
                    maybe_timepoint=None,
                    call=inner,
                    max_weight=max_weight,
                )
            )
        else:
            composed = await substrate.compose(
                multisig_call(
                    "approve_as_multi",
                    account_mode=self.account_mode,
                    threshold=self.threshold,
                    other_signatories=_sorted_signatories(self.other_signatories),
                    maybe_timepoint=_timepoint(self.timepoint),
                    call_hash=inner.call_hash,
                    max_weight=max_weight,
                )
            )
        # Preserve the approval origin's deposit check; outer fee routing is
        # resolved by the executor after all proxy/multisig wrappers exist.
        await check_multisig_funds(
            substrate,
            signer_ss58=view.ss58_address,
            threshold=self.threshold,
            opening=self.timepoint is None,
            signer_label=getattr(wallet, "name", None),
        )
        return BuiltCall(
            composed,
            {
                **_inner_call_extras(inner),
                "multisig_defers_inner": True,
                "multisig_approvals": [
                    {
                        "payer": view.ss58_address,
                        "threshold": self.threshold,
                        "opening": self.timepoint is None,
                    }
                ],
            },
        )

    async def warnings(self, substrate, signer_address: str) -> list[str]:
        if self.timepoint is not None:
            return []
        warning = await multisig_opening_shortfall(
            substrate, signer_ss58=signer_address, threshold=self.threshold
        )
        return [warning] if warning else []

    def summary(self) -> str:
        return (
            f"multisig {self.threshold}-of-{len(self.other_signatories) + 1} "
            f"approve {self.call.get('op')}"
        )


@register
@dataclass(init=False)
class MultisigCancel(Intent):
    """Cancel an ongoing multisig operation (only the original depositor may).

    Abandons a pending operation before it collects enough approvals: the
    stored approvals are discarded and the deposit reserved at opening is
    returned. Only the signatory who opened the operation (and paid the
    deposit) may cancel it. The threshold, signatory set, original call hash,
    and opening ``timepoint`` must all match the pending operation exactly.
    The original ``call`` is retained for display, never rebuilt. Pass its
    committed ``call_hash`` or let the SDK find it by the opening timepoint.
    """

    op = "multisig_cancel"
    signer = "coldkey"
    wraps = (
        ("Multisig", "cancel_as_multi"),
        ("Multisig", "cancel_as_multi_safe"),
    )

    threshold: int = field(metadata={"help": THRESHOLD_HELP})
    other_signatories: list = field(metadata={"help": OTHER_SIGNATORIES_HELP})
    timepoint: dict = field(
        metadata={
            "help": "Block height and extrinsic index of the approval that opened the "
            'operation, as a JSON object {"height": ..., "index": ...}. Required — '
            "it identifies which pending operation to cancel."
        }
    )
    call: Optional[dict] = field(
        default=None,
        metadata={"help": "Original intent, retained for display only; never rebuilt to cancel."},
    )
    account_mode: str = field(
        default="legacy",
        kw_only=True,
        metadata={"help": "Account derivation mode: legacy or safe; must match every approval."},
    )
    call_hash: Optional[str] = field(
        default=None,
        kw_only=True,
        metadata={
            "help": "Original committed 32-byte call hash as 0x-prefixed hex. When omitted, "
            "find the pending operation by its opening timepoint; never rebuild the inner call."
        },
    )

    def __init__(
        self,
        threshold: int,
        other_signatories: list,
        call: Optional[dict] = None,
        timepoint: Optional[dict] = None,
        *,
        account_mode: str = "legacy",
        call_hash: Optional[str] = None,
    ):
        # Keep the original positional call/timepoint order while allowing a
        # saved commitment to cancel without an available semantic intent.
        if timepoint is None:
            raise TypeError("cancel requires a timepoint")
        self.threshold = threshold
        self.other_signatories = other_signatories
        self.call = call
        self.timepoint = timepoint
        self.account_mode = account_mode
        self.call_hash = call_hash

    async def build(self, substrate, wallet: Any):
        from .._policy import evaluate_policy

        signer = self.coldkey_address(wallet)
        _validate_multisig(self.threshold, self.other_signatories, signer)
        others = _sorted_signatories(self.other_signatories)
        warn_legacy_mldsa(self.account_mode, public_view(wallet, "coldkey"))
        account = substrate.multisig_account(
            [signer, *others], self.threshold, account_mode=self.account_mode
        )
        pending = None
        if self.call_hash is None:
            rows = await substrate.query_map("Multisig", "Multisigs", [account.ss58_address])
            entries = [row async for row in rows] if hasattr(rows, "__aiter__") else list(rows)
            pending = [
                {
                    "call_hash": key[0]
                    if isinstance(key, (list, tuple)) and len(key) == 1
                    else key,
                    "timepoint": value["when"],
                }
                for key, value in entries
            ]
        committed = evaluate_policy(
            "transaction.multisig_cancel",
            {"call_hash": self.call_hash, "timepoint": self.timepoint, "pending": pending},
        )
        return await substrate.compose(
            multisig_call(
                "cancel_as_multi",
                account_mode=self.account_mode,
                threshold=self.threshold,
                other_signatories=others,
                timepoint=committed["timepoint"],
                call_hash=bytes.fromhex(committed["call_hash"][2:]),
            )
        )

    def summary(self) -> str:
        return (
            f"cancel multisig operation for {self.call.get('op')}"
            if self.call
            else "cancel multisig operation"
        )
