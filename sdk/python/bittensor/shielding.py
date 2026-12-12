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


async def _storage_present(
    substrate, module: str, storage: str, params: list, *, block_hash: Optional[str] = None
) -> bool:
    """True when ``module.storage(params)`` exists; missing storage items are absent.

    ``StorageFunctionNotFound`` means the runtime has no such map (treat as
    absent). Any other failure — RPC, decode, transport — propagates so callers
    do not silently treat a failed PQ/policy read as "no registration".
    """
    try:
        return await substrate.storage_exists(module, storage, params, block_hash=block_hash)
    except StorageFunctionNotFound:
        return False


def _commitment_alg(record: Any) -> Optional[str]:
    if not isinstance(record, dict):
        return None
    alg = record.get("alg")
    if isinstance(alg, dict):
        return next(iter(alg), None)
    return alg if isinstance(alg, str) else None


def _commitment_hash_bytes(record: Any) -> bytes:
    """Decode ``KeyCommitment.hash`` (H256) from SCALE/JSON shapes."""
    if not isinstance(record, dict):
        return b""
    value = record.get("hash")
    if value is None:
        return b""
    if isinstance(value, str):
        return bytes.fromhex(value.removeprefix("0x"))
    return bytes(value)


def _is_nonzero_mldsa65_commitment(record: Any) -> bool:
    """Mirror ``PqKeys::is_non_ecc_pq_bound``'s commitment arm."""
    alg = _commitment_alg(record)
    if alg not in ("MlDsa65", "mlDsa65"):
        return False
    digest = _commitment_hash_bytes(record)
    return bool(digest) and digest != bytes(32)


async def _pq_commitment_of(substrate, account: str, *, block_hash: Optional[str] = None) -> Any:
    """Return the decoded ``PqKeys.PqCommitmentOf`` entry, or ``None`` if absent."""
    try:
        return await substrate.query("PqKeys", "PqCommitmentOf", [account], block_hash=block_hash)
    except StorageFunctionNotFound:
        return None


async def _proxy_account_policy_allows(
    substrate, *, real: str, delegate: str, block_hash: Optional[str] = None
) -> bool:
    """Mirror ``HashedProxyPolicy`` / ``compatible_authority(real, delegate)``.

    ``pallet_proxy::is_real_pays_fee`` requires both RealPaysFee consent and
    ``T::AccountPolicy::contains(&(real, delegate))``. After PQ migration or
    recovery, a stored consent for a classical delegate must not make ``real``
    pay fees the runtime would refuse to sponsor.
    """
    real_mldsa = await _storage_present(
        substrate, "HashedAccounts", "MlDsaAccounts", [real], block_hash=block_hash
    )
    real_derived = await _storage_present(
        substrate, "HashedAccounts", "DerivedAuthorities", [real], block_hash=block_hash
    )
    real_hashed = await _storage_present(
        substrate, "HashedAccounts", "Accounts", [real], block_hash=block_hash
    )
    real_stateless = await _storage_present(
        substrate, "HashedAccounts", "StatelessPqAuthorities", [real], block_hash=block_hash
    )
    real_pq_key = await _storage_present(
        substrate, "PqKeys", "PqKeyOf", [real], block_hash=block_hash
    )
    real_commitment = await _pq_commitment_of(substrate, real, block_hash=block_hash)
    # ``is_non_ecc_pq_bound``: revealed PqKeyOf or nonzero MlDsa65 commitment.
    real_non_ecc_pq = real_pq_key or _is_nonzero_mldsa65_commitment(real_commitment)
    # ``is_bound``: any PqKeyOf or any PqCommitmentOf entry.
    real_pq_bound = real_pq_key or real_commitment is not None

    # SecurityFloor for ``real`` (see runtime hashed_auth::compatible_authority).
    if real_mldsa or real_derived:
        floor = "pq"
    elif real_hashed:
        floor = "pq" if (real_non_ecc_pq or real_stateless) else "committed"
    elif real_stateless or real_non_ecc_pq:
        floor = "pq"
    elif real_pq_bound:
        floor = "committed"
    else:
        floor = "unrestricted"

    if floor == "unrestricted":
        return True

    delegate_verified = await _storage_present(
        substrate,
        "HashedAccounts",
        "VerifiedDerivedPq",
        [delegate],
        block_hash=block_hash,
    )
    delegate_mldsa = await _storage_present(
        substrate, "HashedAccounts", "MlDsaAccounts", [delegate], block_hash=block_hash
    )
    delegate_stateless = await _storage_present(
        substrate,
        "HashedAccounts",
        "StatelessPqAuthorities",
        [delegate],
        block_hash=block_hash,
    )
    delegate_pq_key = await _storage_present(
        substrate, "PqKeys", "PqKeyOf", [delegate], block_hash=block_hash
    )
    delegate_hashed = await _storage_present(
        substrate, "HashedAccounts", "Accounts", [delegate], block_hash=block_hash
    )
    delegate_derived = await _storage_present(
        substrate, "HashedAccounts", "DerivedAuthorities", [delegate], block_hash=block_hash
    )
    delegate_commitment = await _pq_commitment_of(substrate, delegate, block_hash=block_hash)
    delegate_non_ecc_pq = delegate_pq_key or _is_nonzero_mldsa65_commitment(delegate_commitment)
    delegate_pq_bound = delegate_pq_key or delegate_commitment is not None

    if floor == "pq":
        # PqRequired / ExternalPqAuthority::contains = is_non_ecc_pq_bound.
        return bool(
            delegate_verified or delegate_mldsa or delegate_stateless or delegate_non_ecc_pq
        )
    # Committed / ExternalPqAuthority::is_committed = is_bound (any PqKeys entry).
    return bool(
        delegate_hashed
        or delegate_mldsa
        or delegate_derived
        or delegate_stateless
        or delegate_pq_bound
    )


# Proxy types that never receive the universal MevShield.submit_encrypted grant
# (``supports_recipient_guards`` is false for Validate/Weights; deprecated types
# are also excluded). Mirrors ``runtime/src/proxy_filters/mod.rs``.
_SHIELD_CARRIER_EXCLUDED_PROXY_TYPES = frozenset(
    {
        "Validate",
        "Weights",
        "Triumvirate",
        "Senate",
        "Governance",
        "RootWeights",
        "GammaSpend",
    }
)


async def _proxy_allows_shield_carrier_sponsorship(
    substrate, *, real: str, delegate: str, block_hash: Optional[str] = None
) -> bool:
    """True when ``delegate`` holds a zero-delay proxy on ``real`` that can carry Shield.

    Mirrors ``proxy_allows_fee_sponsorship`` for the carrier's inner call
    ``MevShield.submit_encrypted``: a matching zero-delay grant whose type is
    not Validate/Weights/deprecated (those never get the universal carrier
    grant). Missing ``Proxies`` storage is treated as no sponsorship.
    """
    try:
        proxies_val = await substrate.query("Proxy", "Proxies", [real], block_hash=block_hash)
    except StorageFunctionNotFound:
        return False
    grants = (proxies_val or ([], 0))[0] or []
    for grant in grants:
        if grant.get("delegate") != delegate:
            continue
        if int(grant.get("delay", 0) or 0) != 0:
            continue
        proxy_type = str(grant.get("proxy_type") or "")
        if proxy_type in _SHIELD_CARRIER_EXCLUDED_PROXY_TYPES:
            continue
        return True
    return False


async def shield_carrier_fee_payer(
    substrate, *, real: str, delegate: str, block_hash: Optional[str] = None
) -> str:
    """The account charged for ``delegate``'s proxied carrier ``Proxy.proxy(real, ...)``.

    Matches the runtime fee path for a Shield carrier: ``real`` pays only when
    (1) it has opted in with ``Proxy.set_real_pays_fee`` for ``delegate``,
    (2) ``AccountPolicy`` still allows that pair (post-quantum / hashed
    delegates), and (3) ``delegate`` holds a zero-delay proxy on ``real`` whose
    type filter admits ``MevShield.submit_encrypted`` (same gate as
    ``proxy_allows_fee_sponsorship`` in ``transaction_payment_wrapper.rs``).
    Otherwise the signing delegate pays.

    All consent, AccountPolicy, and Proxies reads use one block hash so a
    mid-scan consent revoke or PQ migration cannot mix states from different
    heads. Pass ``block_hash`` when the caller will also check balances at that
    pin; otherwise the current chain head is pinned once here.

    Missing consent storage (older runtime) is treated as no opt-in. Unexpected
    RPC/decode failures propagate so preview cannot invent a payer from a
    failed policy read.
    """
    if block_hash is None:
        block_hash = await substrate.block_hash()
    try:
        consent = await substrate.storage_exists(
            "Proxy", "RealPaysFeeConsentV1", [real, delegate], block_hash=block_hash
        )
    except StorageFunctionNotFound:
        return delegate
    if not consent:
        return delegate
    eligible = await _proxy_account_policy_allows(
        substrate, real=real, delegate=delegate, block_hash=block_hash
    )
    if not eligible:
        return delegate
    if not await _proxy_allows_shield_carrier_sponsorship(
        substrate, real=real, delegate=delegate, block_hash=block_hash
    ):
        return delegate
    return real
