"""Submission defaults for calls that establish protected account identities."""

from __future__ import annotations

import warnings
from typing import Any, Optional

from ._generated import calls as generated_calls
from ._transport.errors import StorageFunctionNotFound
from .fee_filters import _arg_value, _call_dict
from .result import BittensorError

ACCOUNT_REGISTRATION_CALLS = frozenset(
    {
        ("HashedAccounts", "register"),
        ("HashedAccounts", "register_derived"),
        ("HashedAccounts", "register_derived_sponsored"),
        ("Proxy", "create_protected_pure"),
        ("Utility", "as_protected_derivative"),
    }
)

UNCAPPED_BURNED_REGISTRATION_CALLS = frozenset(
    {("SubtensorModule", "register"), ("SubtensorModule", "burned_register")}
)
CAPPED_BURNED_REGISTRATION_CALLS = frozenset({("SubtensorModule", "register_limit")})


BURNED_REGISTRATION_CALLS = UNCAPPED_BURNED_REGISTRATION_CALLS | CAPPED_BURNED_REGISTRATION_CALLS


# Only recurse through RuntimeCall arguments, never arbitrary descriptor/data fields.
_SINGLE_CALL_WRAPPERS = frozenset(
    {
        ("Proxy", "proxy"),
        ("Proxy", "proxy_announced"),
        ("Multisig", "as_multi"),
        ("Multisig", "as_multi_safe"),
        ("Multisig", "as_multi_threshold_1"),
        ("Multisig", "as_multi_threshold_1_safe"),
        ("Utility", "as_derivative"),
        ("Utility", "as_safe_derivative"),
        ("Utility", "as_protected_derivative"),
        ("Utility", "dispatch_as"),
        ("Utility", "dispatch_as_fallible"),
        ("Utility", "with_weight"),
        ("Sudo", "sudo"),
        ("Sudo", "sudo_unchecked_weight"),
        ("Sudo", "sudo_as"),
    }
)


async def iter_dispatch_calls(substrate, call: Any):
    """Read the calls a builder or composed RuntimeCall can dispatch."""
    decoded = _call_dict(call)
    if decoded is None and isinstance(call, dict) and len(call) == 1:
        # RuntimeCall enum input: {"Utility": {"batch_all": {"calls": [...]}}}.
        module, variants = next(iter(call.items()))
        if isinstance(variants, dict) and len(variants) == 1:
            function, params = next(iter(variants.items()))
            if isinstance(params, dict):
                decoded = {
                    "call_module": module,
                    "call_function": function,
                    "call_args": [{"name": k, "value": v} for k, v in params.items()],
                }
    if decoded is None:
        data = getattr(call, "data", call)
        if not isinstance(data, (bytes, bytearray, str)):
            return
        decoded = await substrate.decode_scale("Call", data)
    pair = (decoded["call_module"], decoded["call_function"])
    yield pair, decoded
    children = []
    if pair in _SINGLE_CALL_WRAPPERS:
        children = [_arg_value(decoded, "call")]
    elif pair == ("Utility", "if_else"):
        children = [_arg_value(decoded, "main"), _arg_value(decoded, "fallback")]
    elif pair[0] == "Utility" and pair[1] in {"batch", "batch_all", "force_batch"}:
        children = _arg_value(decoded, "calls") or []
    for child in children:
        if child is not None:
            async for nested in iter_dispatch_calls(substrate, child):
                yield nested


async def contains_account_registration(substrate, call: Any) -> bool:
    """Recognize registration in builders, decoded calls and composed SCALE calls."""
    async for pair, _decoded in iter_dispatch_calls(substrate, call):
        if pair in ACCOUNT_REGISTRATION_CALLS:
            return True
    return False


async def ensure_shield_fallback_allowed(substrate) -> None:
    """During and after a scheduled PQ Aura rotation, wait for a fresh announcement."""
    try:
        scheduled = await substrate.storage_exists("AdminUtils", "PqAuraFromSlot")
    except StorageFunctionNotFound:
        return  # Runtimes predating PQ Aura have no activation slot.
    if scheduled:
        raise BittensorError(
            "MEV Shield has no announced key for the upcoming PQ Aura author. "
            "Retry when MevShield.NextKey is available, or explicitly choose unshielded submission."
        )


async def burned_registration_requires_shield(substrate, call: Any) -> bool:
    """Require a capped registration when submitting fresh raw calls."""
    required = False
    async for pair, decoded in iter_dispatch_calls(substrate, call):
        if pair == ("Crowdloan", "create"):
            stored_call = _arg_value(decoded, "call")
            if stored_call is not None:
                async for nested, _ in iter_dispatch_calls(substrate, stored_call):
                    if nested in BURNED_REGISTRATION_CALLS:
                        raise ValueError(
                            "Crowdloan finalization cannot include burned registration"
                        )
        if pair in UNCAPPED_BURNED_REGISTRATION_CALLS:
            raise ValueError(
                "use SubtensorModule.register_limit with limit_price in RAO for burned registration"
            )
        required |= pair in CAPPED_BURNED_REGISTRATION_CALLS
    return required


async def registration_shield_default(substrate, call: Any) -> bool:
    """Use Shield for registration when available; report a default-only fallback."""
    if not await contains_account_registration(substrate, call):
        return False
    if await substrate.mev_next_key() is not None:
        return True
    await ensure_shield_fallback_allowed(substrate)
    warnings.warn(
        "MEV Shield is not active on this network; submitting account registration "
        "unshielded. Pass shielded=True to require encrypted submission.",
        UserWarning,
        stacklevel=3,
    )
    return False


async def compose_shield_carrier(
    substrate,
    ciphertext: bytes,
    *,
    real: Optional[str] = None,
    proxy_type: Optional[str] = None,
) -> Any:
    """Compose the signed outer call that carries a Shield ciphertext.

    Without ``real`` this is ``MevShield.submit_encrypted(ciphertext)``. With
    ``real`` the carrier is wrapped in exactly one
    ``Proxy.proxy(real, force_proxy_type, submit_encrypted)``. The runtime
    recognizes only these two shapes; a nested proxy, ``proxy_announced`` or
    a batch around ``submit_encrypted`` is not a carrier and is never decrypted.

    The proxied form lets a delegate submit the carrier for ``real``. When
    ``real`` has opted in with ``RealPaysFee`` for this delegate, ``real``
    pays the carrier fee. Every proxy type that admits recipient guards
    (all but ``Validate``, ``Weights`` and deprecated types) may dispatch
    ``submit_encrypted``. The carrier only emits an event when it runs. The
    decrypted inner extrinsic still needs its own signature, and its own
    ``Proxy.proxy`` wrap, to act for ``real``.
    """
    from .intents.proxy import check_proxy_type

    carrier = await substrate.compose(
        generated_calls.Call("MevShield", "submit_encrypted", {"ciphertext": bytes(ciphertext)})
    )
    if real is None:
        if proxy_type is not None:
            raise ValueError("proxy_type requires real: only a proxied carrier names one")
        return carrier
    if proxy_type is not None:
        check_proxy_type(proxy_type)
    return await substrate.compose(
        generated_calls.Proxy.proxy(real=real, force_proxy_type=proxy_type, call=carrier)
    )


async def shield_carrier_fee_payer(substrate, *, real: str, delegate: str) -> str:
    """The account charged for ``delegate``'s proxied carrier ``Proxy.proxy(real, ...)``.

    ``real`` pays when it has opted in with ``Proxy.set_real_pays_fee`` for
    ``delegate``; otherwise the signing delegate pays. A failed read reports
    the delegate, which is the more conservative balance to check.
    """
    try:
        consent = await substrate.storage_exists("Proxy", "RealPaysFeeConsentV1", [real, delegate])
    except Exception:
        return delegate
    return real if consent else delegate
