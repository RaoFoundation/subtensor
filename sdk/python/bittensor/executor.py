"""The single choke point for executing intents.

Everything that mutates chain state flows through here: build the call once,
simulate the fee, gather predicted effects/warnings, enforce policy, and only
then sign and submit. ``plan`` does all of that except submitting; ``execute``
adds the submission (and refuses if policy is violated).
"""

from __future__ import annotations

import asyncio
import contextlib
import inspect
from dataclasses import fields as dataclass_fields
from dataclasses import replace
from typing import Any, Optional, cast

# Module import + attribute access (not `from bittensor_core import ...`):
# ty cannot see into the compiled extension, so named imports fail its check.
import bittensor_core as _core

from ._generated import calls as generated_calls
from ._pinned import pinned_inputs
from ._policy import evaluate_policy
from ._substrate import Substrate
from ._transport.contract import CallBytes, UnsignedExtrinsic
from ._transport.extrinsics import MAX_SHIELDED_CIPHERTEXT_BYTES
from ._transport.utils.receipt import nested_dispatch_error
from .balance import Balance
from .error_map import ErrorCode
from .fee_filters import COLDKEY_FEE_WARNING, charges_coldkey_fee
from .hashed import (
    atomic_calls,
    descriptor_bytes,
    has_receiving_setup_inputs,
    hashed_accounts_enabled,
    prepare_recipient_intent,
    protected_account_record,
    quote_hashed_registration_deposit,
    with_recipient_registration,
)
from .intents import Intent, Plan, Policy, list_tools
from .intents import build as build_intent
from .intents._money import UNBOUNDED, gamma_from_units
from .intents.base import BuiltCall, IntentPreflight
from .intents.proxy import check_proxy_type
from .intents.registration import needs_explicit_burn_limit
from .multisig import merge_approval_metadata, multisig_deposit_rao
from .receiving import account_for_read, coerce_payment_address
from .registration_sponsorship import (
    RegistrationSponsorshipCallback,
    authorize_registration_sponsorship,
    registration_sponsorship_quote,
    validate_registration_deposit_limit,
)
from .result import (
    ChainError,
    ExtrinsicResult,
    PolicyError,
    RpcConnectionError,
    chain_error_from_dispatch,
)
from .settings import DEFAULT_ERA_PERIOD, MEV_SHIELD_ERA_PERIOD
from .shielding import (
    burned_registration_requires_shield,
    compose_shield_carrier,
    contains_account_registration,
    registration_shield_default,
    shield_carrier_fee_payer,
)
from .signing import (
    WalletLike,
    as_wallet,
    is_address_param,
    public_view,
    resolve_signer,
)
from .sp_core import (
    HASHED_CRYPTO_TYPES,
    PQ_CRYPTO_TYPES,
    Keypair,
    is_hashed_account_key,
    is_off_curve,
    is_stateless_pq,
    ss58_decode,
)

# Transaction-pool rejections that resolve themselves within a block or so (a
# competing extrinsic at the same nonce, or a race against pool state). Worth
# resubmitting; a fresh nonce is fetched on every attempt.
_TRANSIENT_SUBSTRINGS = (
    "priority is too low",
    "transaction is outdated",
    "stale",
)

# Allow transient RPC/head lag while keeping both shielded-receipt polling
# phases bounded: ~4 block-times of slack per block of a shield era, which
# also covers finality lagging the head.
_SHIELDED_MAX_POLLS = 4 * (MEV_SHIELD_ERA_PERIOD + 1)
_SHIELDED_FINALITY_RPC_RETRIES = 4


def _require_planned_signer(keypair, address: str) -> None:
    """Keep the submitting identity tied to the account used for the plan."""
    if bytes(ss58_decode(keypair.ss58_address)) != bytes(ss58_decode(address)):
        raise ValueError("signing identity does not match the planned account")


class _FeeAddressView:
    """Public-only keypair shape for fee estimation (zeroed signature)."""

    crypto_type = 1  # sr25519

    def __init__(self, address: str):
        self.ss58_address = address
        self.public_key = bytes(ss58_decode(address))


class _FeePeriodView:
    """Keep intent-specific reserve quotes on the actual signer and signing era."""

    def __init__(self, substrate: Substrate, period: Optional[int], signer):
        self.substrate = substrate
        self.period = period
        self.signer = signer

    def __getattr__(self, name):
        return getattr(self.substrate, name)

    async def estimate_fee(self, call, keypair) -> Balance:
        # Address-only intent previews cannot infer an MS or hashed proof shape.
        # Preserve a different payer rather than substituting this wallet for it.
        if bytes(ss58_decode(keypair.ss58_address)) == bytes(ss58_decode(self.signer.ss58_address)):
            keypair = self.signer
        return await self.substrate.estimate_fee(call, keypair, period=self.period)

    async def estimate_weight(self, call, keypair) -> dict:
        if bytes(ss58_decode(keypair.ss58_address)) == bytes(ss58_decode(self.signer.ss58_address)):
            keypair = self.signer
        return await self.substrate.estimate_weight(call, keypair, period=self.period)


async def estimate_shielded_carrier_fee(
    substrate: Substrate,
    fee_payer: Any,
    call: Any,
    *,
    period: int = MEV_SHIELD_ERA_PERIOD,
    carrier_real: Optional[str] = None,
    carrier_proxy_type: Optional[str] = None,
) -> Balance:
    """Estimate the outer fee from the actual inner call, without private-key access.

    ``carrier_real`` quotes a proxied carrier, ``Proxy.proxy(carrier_real,
    submit_encrypted)``, signed by ``fee_payer`` as the delegate. The amount is
    the same whichever account ``RealPaysFee`` charges it to.
    """
    public = (
        _FeeAddressView(fee_payer)
        if isinstance(fee_payer, str)
        else public_view(fee_payer, "coldkey")
    )
    if isinstance(fee_payer, str) and (
        await hashed_accounts_enabled(substrate) is True
        or await substrate.constant("HashedAccounts", "MlDsaRegistrationDeposit") is not None
    ):
        kind, record = await protected_account_record(substrate, fee_payer)
        if kind in ("v1", "mldsa"):
            public = Keypair.from_hashed_descriptor(descriptor_bytes(record["descriptor"]))
            if public.ss58_address != fee_payer:
                raise ValueError("registered hashed descriptor does not match the fee payer")
    call = await substrate.compose(call)
    carrier = (
        {}
        if carrier_real is None
        else {"carrier_real": carrier_real, "carrier_proxy_type": carrier_proxy_type}
    )
    return await substrate.estimate_shielded_carrier_fee(call, public, period=period, **carrier)


def _is_transient(result: ExtrinsicResult) -> bool:
    if result.data.get("submission_outcome_unknown", False):
        return False
    message = (result.message or "").lower()
    return any(needle in message for needle in _TRANSIENT_SUBSTRINGS)


def _is_sudo_call(call: Any) -> bool:
    """Whether ``call`` is already a composed ``Sudo.sudo`` wrapper."""
    module = getattr(call, "module", None) or getattr(call, "call_module", None)
    function = getattr(call, "function", None) or getattr(call, "call_function", None)
    return module == "Sudo" and function == "sudo"


async def nest_origin_wrappers(
    substrate: Substrate,
    call: Any,
    *,
    sudo: bool = False,
    proxy_for: Optional[str] = None,
    proxy_type: Optional[str] = None,
) -> Any:
    """Wrap a call in Sudo, then Proxy. Same order for intents and raw ``btcli call``.

    Each layer composes its inner call first so the outer builder receives
    chain-ready SCALE. The returned value is a generated builder when a wrap
    was applied, or the original call when neither wrap is set.
    """
    if sudo and not _is_sudo_call(call):
        inner = call if hasattr(call, "data") else await substrate.compose(call)
        call = generated_calls.Sudo.sudo(call=inner)
    if proxy_for is not None:
        if proxy_type is not None:
            check_proxy_type(proxy_type)
        inner = call if hasattr(call, "data") else await substrate.compose(call)
        call = generated_calls.Proxy.proxy(real=proxy_for, force_proxy_type=proxy_type, call=inner)
    return call


_MULTISIG_CARRIER_OPS = frozenset(
    {
        "multisig_approve",
        "multisig_cancel",
        "multisig_execute",
        "multisig_threshold_1",
    }
)


def _carrier_options(
    proxied_carrier: bool,
    proxy_for: Optional[str],
    proxy_type: Optional[str],
    *,
    intent: Optional[Intent] = None,
) -> dict:
    """Carrier routing for ``proxied_carrier``: wrap it in ``Proxy.proxy(proxy_for)``."""
    if not proxied_carrier:
        return {}
    if proxy_for is None:
        raise ValueError("proxied_carrier requires proxy_for: the real account to act for")
    if intent is not None and getattr(intent, "op", None) in _MULTISIG_CARRIER_OPS:
        raise ValueError(
            "proxied_carrier cannot apply to a multisig approval: the multisig, "
            "not the member signing the carrier, is the registered proxy"
        )
    return {"carrier_real": proxy_for, "carrier_proxy_type": proxy_type}


async def _next_block(substrate: Substrate, inner_end: int) -> None:
    """Wait up to two block times for the next block, unless a carrier landing
    three blocks after it would miss the inner era ending at ``inner_end``.

    The wait only lines the key read up with a block's arrival; a chain that
    produces no block in time, or a head read that fails, leaves the key read
    where it is. Polling sees every new head, which a stalled subscription would not.
    """

    async def wait(interval: float) -> None:
        head = await substrate.block_number()
        if head + 3 >= inner_end:
            return
        while True:
            await asyncio.sleep(interval)
            if await substrate.block_number() > head:
                return

    with contextlib.suppress(asyncio.TimeoutError, ChainError, RpcConnectionError):
        block_time = await substrate.block_time()
        # About once a second on mainnet's 12-second blocks.
        await asyncio.wait_for(wait(block_time / 12), 2 * block_time)


@contextlib.contextmanager
def _confirm_no_broadcast_on_failure():
    """The enclosed preparation must not call the author RPC."""
    try:
        yield
    except BaseException as error:
        error.submission_not_broadcast = True
        raise


async def _prepare_shielded_signer(keypair) -> None:
    """Label two-stage signers and warm up Vault before the 8-block era starts.

    Signers a person approves (Vault, the extension, Ledger) have
    ``shield_stage``: the approval being asked for, 1 or 2, and 0 outside a
    shielded submission. Vault and the extension use it so their UI can say
    "1 of 2". Vault's ``warm_up`` opens the page and camera before the first
    QR, so the mortal era does not start while the user is still unlocking
    the phone.
    """
    if hasattr(keypair, "shield_stage"):
        keypair.shield_stage = 1
    warm_up = getattr(keypair, "warm_up", None)
    if not callable(warm_up):
        return
    result = warm_up()
    if inspect.isawaitable(result):
        await result


async def _coerce_addresses(substrate: Substrate, intent: Intent) -> Intent:
    """Normalize the intent's ``*_ss58`` / ``*_ss58s`` fields: a ``Wallet``,
    keypair, or signer passed where an address string is expected becomes its
    receiving address (hotkey fields take the wallet's hotkey, others its
    coldkey). Hashed inputs retain their complete descriptor until construction.
    Returns a new intent only when something needed coercing."""
    changes = {}
    for field in dataclass_fields(intent):
        if not is_address_param(field.name):
            continue
        value = getattr(intent, field.name)
        if value is None:
            continue
        coerced = await coerce_payment_address(substrate, value, field.name)
        if coerced is not value:
            changes[field.name] = coerced
    return replace(intent, **changes) if changes else intent


class _OriginView:
    """Public-only account view so semantic build sees the dispatch origin.

    Used when ``proxy_for`` is set: ``add_stake(all)`` and similar origin
    lookups must read the proxied account, not the delegate or a multisig
    member. ``public_view`` / ``coldkey_address`` only need ``ss58_address``.
    """

    crypto_type = 1

    def __init__(self, address: str, *, wallet: Any = None):
        self.ss58_address = address
        self.public_key = bytes(ss58_decode(address))
        # Keep public recipient discovery separate from the dispatch identity.
        self._wallet = getattr(wallet, "_wallet", wallet)


async def _compose_nested_intent_call(substrate, intent, wallet, *, wrapper: str):
    """Return the guarded call and safety metadata for its enclosing dispatch.

    Dispatch wrappers must propagate the metadata: an outer atomic batch must
    reject an inner guarded batch before a proxy or multisig consumes approval.
    """
    call, extras = await _compose_intent_call(
        substrate,
        intent,
        wallet,
        wrap_sender_deposit_guard=False,
        announced=wrapper == "announced proxy",
    )
    if extras.get("hashed_registration"):
        raise ValueError(
            "register the hashed recipient first using a direct sponsor wallet; "
            f"initial registration cannot be wrapped in {wrapper}"
        )
    return call, extras


async def _sender_auto_register_deposit_quote(
    substrate: Substrate,
    wallet: WalletLike,
    intent: Intent,
    call: Any,
) -> tuple[int, bool]:
    """Return ``(deposit_rao, configurable)`` locked on first spend by an unregistered off-curve
    rotating sender, or ``(0, False)`` if already registered, Sudo-exempt, or unsupported."""
    try:
        signer_pub = public_view(wallet, intent.signer)
    except Exception:
        return 0, False
    crypto_type = getattr(signer_pub, "crypto_type", None)
    if crypto_type not in HASHED_CRYPTO_TYPES or not is_off_curve(signer_pub):
        return 0, False
    if await substrate.constant("HashedAccounts", "OffCurveAutoRegister") is not True:
        return 0, False
    mldsa = crypto_type in PQ_CRYPTO_TYPES
    storage = "MlDsaAccounts" if mldsa else "Accounts"
    record = await substrate.query("HashedAccounts", storage, [signer_pub.ss58_address])
    if record is not None:
        return 0, False
    raw_substrate = getattr(substrate, "_substrate", substrate)
    head = await substrate.block_hash()
    is_sudo_key_at = getattr(raw_substrate, "_is_sudo_key_at", None)
    if head and callable(is_sudo_key_at):
        try:
            is_sudo = await is_sudo_key_at(
                signer_pub.ss58_address,
                head,
                call=call,
                pq_outer_signer=mldsa,
                rotating_pq_outer_signer=mldsa,
            )
        except TypeError:
            try:
                is_sudo = await is_sudo_key_at(
                    signer_pub.ss58_address, head, call=call, pq_outer_signer=mldsa
                )
            except TypeError:
                is_sudo = await is_sudo_key_at(signer_pub.ss58_address, head, call=call)
        if is_sudo:
            return 0, False
    legacy_constant = "MlDsaRegistrationDeposit" if mldsa else "RegistrationDeposit"
    quote = await quote_hashed_registration_deposit(substrate, legacy_constant, block_hash=head)
    return max(0, int(quote.amount_rao)), bool(quote.configurable)


async def _with_shield_carrier_deposit_extras(
    substrate: Substrate,
    wallet: WalletLike,
    intent: Intent,
    extras: dict,
) -> dict:
    """Include the outer MEV Shield carrier's first-spend auto-registration reserve
    in preflight and ``Policy.max_spend_tao`` checks before signing."""
    if "shield_carrier_auto_register_deposit_rao" in extras:
        return extras
    try:
        signer_pub = public_view(wallet, intent.signer)
    except Exception:
        return extras
    crypto_type = getattr(signer_pub, "crypto_type", None)
    if crypto_type not in HASHED_CRYPTO_TYPES or not is_off_curve(signer_pub):
        return extras
    carrier_probe = await substrate.compose(
        generated_calls.Call("MevShield", "submit_encrypted", {"ciphertext": b""})
    )
    carrier_deposit, carrier_configurable = await _sender_auto_register_deposit_quote(
        substrate, wallet, intent, carrier_probe
    )
    existing_deposit = int(extras.get("sender_auto_register_deposit_rao", 0))
    updated = {
        **extras,
        "shield_carrier_auto_register_deposit_rao": carrier_deposit,
        "shield_carrier_auto_register_configurable": carrier_configurable,
    }
    effective_deposit = max(existing_deposit, carrier_deposit)
    if effective_deposit > 0:
        updated["sender_auto_register_deposit_rao"] = effective_deposit
    return updated


async def _with_sender_auto_register_deposit_guard(
    substrate: Substrate,
    call: Any,
    sender_deposit: int,
    *,
    configurable: bool,
) -> Any:
    """Bind the quoted live registration deposit (including configurable zero quotes
    and PoW registration) into the outer atomic batch so a governance deposit hike
    after signing aborts before off-curve auto-registration reserves funds."""
    if sender_deposit < 0 or not configurable:
        return call
    from .fee_filters import _arg_value, _call_dict

    leaves = await atomic_calls(substrate, call)
    if leaves:
        first = _call_dict(leaves[0])
        if first is None and hasattr(leaves[0], "data"):
            first = await substrate.decode_scale("Call", leaves[0].data)
        if isinstance(first, dict) and (first.get("call_module"), first.get("call_function")) == (
            "HashedAccounts",
            "check_registration_deposit",
        ):
            existing_max = int(_arg_value(first, "max_deposit") or 0)
            guard = await substrate.compose(
                generated_calls.Call(
                    "HashedAccounts",
                    "check_registration_deposit",
                    {"max_deposit": min(existing_max, sender_deposit)},
                )
            )
            return await substrate.compose(
                generated_calls.Utility.batch_all(calls=[guard, *leaves[1:]])
            )
    guard = await substrate.compose(
        generated_calls.Call(
            "HashedAccounts",
            "check_registration_deposit",
            {"max_deposit": sender_deposit},
        )
    )
    return await substrate.compose(generated_calls.Utility.batch_all(calls=[guard, *leaves]))


async def _compose_intent_call(
    substrate: Substrate,
    intent: Intent,
    wallet: WalletLike,
    *,
    proxy_for: Optional[str] = None,
    proxy_type: Optional[str] = None,
    wrap_sender_deposit_guard: bool = True,
    announced: bool = False,
) -> tuple[Any, dict]:
    """Compose semantic call -> sudo -> proxy -> execution adapter."""
    # Older announced payloads may still need to be reconstructed for replay.
    if (
        not announced
        and intent.op
        in {
            "batch",
            "multisig_execute",
            "multisig_threshold_1",
            "multisig_approve",
        }
        and needs_explicit_burn_limit(intent)
    ):
        raise ValueError("this burned registration requires an explicit max_burn_tao")
    proxy_for = await account_for_read(substrate, proxy_for)
    extras: dict = {"proxy_for": proxy_for} if proxy_for is not None else {}
    semantic = await _coerce_addresses(substrate, intent.semantic_intent())
    prepared, recipients = await prepare_recipient_intent(substrate, semantic)
    pinned = getattr(intent, "inner_call_data", None)
    # Reconstruct recipient guards and origin wrappers, retaining approved
    # dynamic inputs instead of deriving fresh prices/amounts for later rounds.
    verify_pinned = bool(pinned) and (
        semantic.requires_build_for_policy()
        or await has_receiving_setup_inputs(substrate, wallet, semantic)
    )
    if pinned and not verify_pinned:
        # Later multisig rounds approve round 1's exact bytes. Rebuilds are
        # not always stable (timelock commits, ``--all`` balances) and would
        # throw before wrap_call can apply the pin.
        wrapped = await intent.wrap_call(substrate, wallet, None)
        if isinstance(wrapped, BuiltCall):
            final_call = wrapped.call
            final_extras = merge_approval_metadata(extras, wrapped.extras)
        else:
            final_call = wrapped
            final_extras = extras
        sender_deposit, sender_configurable = await _sender_auto_register_deposit_quote(
            substrate, wallet, intent, final_call
        )
        if sender_deposit or sender_configurable:
            if wrap_sender_deposit_guard:
                final_call = await _with_sender_auto_register_deposit_guard(
                    substrate,
                    final_call,
                    sender_deposit,
                    configurable=sender_configurable,
                )
            if sender_deposit:
                final_extras = {**final_extras, "sender_auto_register_deposit_rao": sender_deposit}
        return final_call, final_extras

    # Proxy is the dispatch origin of the inner call. The multisig adapter's
    # origin_view is the multisig itself — correct only when there is no
    # proxy wrap. With both, build against the proxied account.
    origin = _intent_origin_view(substrate, intent, wallet, proxy_for)
    with (
        pinned_inputs(substrate, bytes.fromhex(pinned.removeprefix("0x")))
        if verify_pinned
        else contextlib.nullcontext()
    ):
        built = await prepared.build(substrate, origin)
    if isinstance(built, BuiltCall):
        call, extras = built.call, merge_approval_metadata(extras, built.extras)
    else:
        call = built

    call, registration = await with_recipient_registration(
        substrate, wallet, prepared, call, recipients=recipients, origin=origin
    )
    if (registration.get("hashed_registration") or extras.get("hashed_registration")) and (
        proxy_for is not None or intent.semantic_intent() is not intent or semantic.origin == "root"
    ):
        raise ValueError(
            "register the hashed recipient first using a direct sponsor wallet; "
            "initial registration cannot be wrapped in proxy, multisig or sudo"
        )
    extras.update(registration)

    wrapped = await nest_origin_wrappers(
        substrate,
        call,
        sudo=semantic.origin == "root",
        proxy_for=proxy_for,
        proxy_type=proxy_type,
    )
    if wrapped is not call:
        call = wrapped if hasattr(wrapped, "data") else await substrate.compose(wrapped)

    if verify_pinned and bytes(call.data) != bytes.fromhex(pinned.removeprefix("0x")):
        raise ValueError(
            "imported multisig call bytes do not match the verified recipient payment and guards "
            "or account creation; "
            "use the same receiving address, amount and origin as the opening approval"
        )
    wrapped = await intent.wrap_call(substrate, wallet, call)
    if isinstance(wrapped, BuiltCall):
        final_call = wrapped.call
        final_extras = merge_approval_metadata(extras, wrapped.extras)
    else:
        final_call = wrapped
        final_extras = extras
    sender_deposit, sender_configurable = await _sender_auto_register_deposit_quote(
        substrate, wallet, intent, final_call
    )
    if sender_deposit or sender_configurable:
        if wrap_sender_deposit_guard:
            final_call = await _with_sender_auto_register_deposit_guard(
                substrate,
                final_call,
                sender_deposit,
                configurable=sender_configurable,
            )
        if sender_deposit:
            final_extras = {**final_extras, "sender_auto_register_deposit_rao": sender_deposit}
    return final_call, final_extras


def _intent_origin_view(
    substrate: Substrate,
    intent: Intent,
    wallet: WalletLike,
    proxy_for: Optional[str] = None,
) -> Any:
    """Account view whose origin dispatches the semantic intent."""
    if proxy_for is None:
        return intent.origin_view(substrate, wallet)
    return _OriginView(proxy_for, wallet=wallet)


def _intent_accounts(
    substrate: Substrate,
    intent: Intent,
    wallet: WalletLike,
    proxy_for: Optional[str] = None,
) -> tuple[str, str]:
    """Return ``(dispatch_origin, fee_payer)`` for a fully wrapped intent."""
    fee_payer = public_view(wallet, intent.signer).ss58_address
    if proxy_for is not None:
        return proxy_for, fee_payer
    origin_view = _intent_origin_view(substrate, intent, wallet, proxy_for)
    dispatch_origin = public_view(origin_view, intent.semantic_intent().signer).ss58_address
    return dispatch_origin, fee_payer


def _with_nested_dispatch_failure(result: ExtrinsicResult) -> ExtrinsicResult:
    """Mark a successful outer dispatch failed when a nested Sudo/Proxy/Multisig Result is Err."""
    if not result.success:
        return result
    inner_error = nested_dispatch_error(result.events)
    if inner_error is None:
        return result
    error = chain_error_from_dispatch(inner_error)
    return replace(
        result,
        success=False,
        message=f"nested call failed: {error.message}",
        error=error,
    )


def _find_event(events: list, module_id: str, event_id: str) -> Optional[Any]:
    """The attributes of the first matching triggered event, or None."""
    for entry in events:
        record = entry.value if hasattr(entry, "value") else entry
        event = record.get("event", record) if isinstance(record, dict) else {}
        if event.get("module_id") == module_id and event.get("event_id") == event_id:
            return event.get("attributes")
    return None


def _event_parts(entry: Any) -> tuple[Optional[str], Optional[str], Any, Optional[int]]:
    """Normalize one decoded event record across transport and test shapes."""
    record = entry.value if hasattr(entry, "value") else entry
    if not isinstance(record, dict):
        return None, None, None, None
    event = record.get("event", record)
    if not isinstance(event, dict):
        return None, None, None, None
    index = record.get("extrinsic_idx")
    try:
        index = int(index) if index is not None else None
    except (TypeError, ValueError):
        index = None
    return event.get("module_id"), event.get("event_id"), event.get("attributes"), index


def _event_netuid(attributes: Any) -> Optional[int]:
    """Read the netuid from named or tuple-style Subtensor events."""
    value = attributes.get("netuid") if isinstance(attributes, dict) else attributes
    if isinstance(value, (list, tuple)):
        value = value[0] if value else None
    try:
        return int(value) if value is not None else None
    except (TypeError, ValueError):
        return None


def _result_block(result: ExtrinsicResult) -> Optional[int]:
    if not result.extrinsic_id:
        return None
    height, _, _ = result.extrinsic_id.partition("-")
    try:
        return int(height)
    except ValueError:
        return None


async def _notify_progress(callback: Any, **progress: Any) -> None:
    if callback is None:
        return
    outcome = callback(progress)
    if inspect.isawaitable(outcome):
        await outcome


async def _cleanup_netuid(substrate: Substrate, block_hash: str) -> Optional[int]:
    """The subnet currently being cleaned, or the next queued for cleanup."""
    status = await substrate.query(
        "SubtensorModule", "CurrentDissolveCleanupStatus", block_hash=block_hash
    )
    if isinstance(status, dict) and status.get("netuid") is not None:
        return int(status["netuid"])
    queue = await substrate.query("SubtensorModule", "DissolveCleanupQueue", block_hash=block_hash)
    if isinstance(queue, (list, tuple)) and queue:
        return int(queue[0])
    return None


async def _complete_subnet_registration(
    substrate: Substrate,
    result: ExtrinsicResult,
    *,
    owner: str,
    hotkey: str,
    on_progress: Any = None,
    timeout: Optional[float] = None,
    deferred_dispatch: bool = False,
) -> ExtrinsicResult:
    """Resolve immediate or queued ``register_network`` to its ``NetworkAdded``.

    A successful register extrinsic can now mean either "created" or merely
    "queued behind subnet dissolution". The receipt decides the fast path. On
    the queued path we follow blocks and only accept a ``NetworkAdded`` whose
    owner and owner-hotkey match this request at that exact block.
    """
    included_at = _result_block(result)
    queued = False
    queued_at: Optional[int] = None
    registration_block: Optional[int] = None
    registration_price_rao: Optional[int] = None
    deregistered_netuid: Optional[int] = None
    cleanup_netuid: Optional[int] = None

    for entry in result.events:
        module, event, attributes, _ = _event_parts(entry)
        if module != "SubtensorModule":
            continue
        if event == "NetworkAdded":
            netuid = _event_netuid(attributes)
            if netuid is not None:
                event_hash = result.block_hash
                if event_hash is None and included_at is not None:
                    event_hash = await substrate.block_hash(included_at)
                locked = await substrate.query(
                    "SubtensorModule", "SubnetLocked", [netuid], block_hash=event_hash
                )
                data = {
                    **result.data,
                    "netuid": netuid,
                    "registration_mode": "immediate",
                    "registered_at_block": included_at,
                }
                if locked is not None:
                    data["registration_price_rao"] = int(locked)
                await _notify_progress(
                    on_progress,
                    stage="registered",
                    mode="immediate",
                    netuid=netuid,
                    block=included_at,
                )
                return replace(result, message=f"Subnet {netuid} registered.", data=data)
        elif event == "NetworkRegistrationQueued":
            queued = True
            queued_at = included_at
            if isinstance(attributes, dict) and attributes.get("registration_block") is not None:
                registration_block = int(attributes["registration_block"])
            if isinstance(attributes, dict) and attributes.get("lock_amount") is not None:
                registration_price_rao = int(attributes["lock_amount"])
        elif event == "NetworkRemoved":
            deregistered_netuid = _event_netuid(attributes)

    # Without the queued event, a normal included register call has no deferred
    # work to follow (e.g. a multisig approval that did not execute the call).
    if not queued and not deferred_dispatch:
        return result

    async def wait() -> ExtrinsicResult:
        nonlocal cleanup_netuid, deregistered_netuid, queued, queued_at
        nonlocal registration_block, registration_price_rao

        # Scan the inclusion block too: on_idle events are not part of the
        # extrinsic receipt, and may follow the register call in that same block.
        first = included_at if included_at is not None else await substrate.block_number()
        last_scanned = first - 1

        async def scan(block: int) -> Optional[ExtrinsicResult]:
            nonlocal cleanup_netuid, deregistered_netuid, queued, queued_at
            nonlocal registration_block, registration_price_rao
            block_hash = await substrate.block_hash(block)
            events = await substrate.events(block_hash)
            target_queue_indices: set[Optional[int]] = set()
            removed_by_index: dict[Optional[int], int] = {}

            for entry in events:
                module, event, attributes, index = _event_parts(entry)
                if module != "SubtensorModule":
                    continue
                if event == "NetworkRegistrationQueued" and isinstance(attributes, dict):
                    if (
                        str(attributes.get("coldkey")) == owner
                        and str(attributes.get("hotkey")) == hotkey
                    ):
                        target_queue_indices.add(index)
                        queued_at = queued_at or block
                        if attributes.get("registration_block") is not None:
                            registration_block = int(attributes["registration_block"])
                        if attributes.get("lock_amount") is not None:
                            registration_price_rao = int(attributes["lock_amount"])
                elif event == "NetworkRemoved":
                    netuid = _event_netuid(attributes)
                    if netuid is not None:
                        removed_by_index[index] = netuid

            if deregistered_netuid is None:
                for index in target_queue_indices:
                    if index in removed_by_index:
                        deregistered_netuid = removed_by_index[index]
                        break

            if target_queue_indices:
                newly_queued = not queued
                queued = True
                if cleanup_netuid is None:
                    cleanup_netuid = deregistered_netuid or await _cleanup_netuid(
                        substrate, block_hash
                    )
                if newly_queued:
                    await _notify_progress(
                        on_progress,
                        stage="queued",
                        block=queued_at,
                        cleanup_netuid=cleanup_netuid,
                        deregistered_netuid=deregistered_netuid,
                    )

            for entry in events:
                module, event, attributes, _ = _event_parts(entry)
                if module != "SubtensorModule" or event != "NetworkAdded":
                    continue
                netuid = _event_netuid(attributes)
                if netuid is None:
                    continue
                actual_owner, actual_hotkey, pending_registrations, locked = await asyncio.gather(
                    substrate.query(
                        "SubtensorModule", "SubnetOwner", [netuid], block_hash=block_hash
                    ),
                    substrate.query(
                        "SubtensorModule", "SubnetOwnerHotkey", [netuid], block_hash=block_hash
                    ),
                    substrate.query(
                        "SubtensorModule", "NetworkRegistrationQueue", block_hash=block_hash
                    ),
                    substrate.query(
                        "SubtensorModule", "SubnetLocked", [netuid], block_hash=block_hash
                    ),
                )
                if str(actual_owner) != owner or str(actual_hotkey) != hotkey:
                    continue
                # Queue processing may skip a failed entry and register a later
                # request. Do not mistake that later subnet for this one merely
                # because it has the same owner/hotkey pair.
                if (
                    queued
                    and registration_block is not None
                    and isinstance(pending_registrations, (list, tuple))
                ):
                    still_pending = any(
                        isinstance(entry, dict)
                        and str(entry.get("coldkey")) == owner
                        and str(entry.get("hotkey")) == hotkey
                        and int(entry.get("registration_block", -1)) == registration_block
                        for entry in pending_registrations
                    )
                    if still_pending:
                        continue
                mode = "after_deregistration" if queued else "immediate"
                data = {
                    **result.data,
                    "netuid": netuid,
                    "registration_mode": mode,
                    "registered_at_block": block,
                }
                if queued_at is not None:
                    data["queued_at_block"] = queued_at
                if queued and cleanup_netuid is not None:
                    data["cleanup_netuid"] = cleanup_netuid
                if queued and deregistered_netuid is not None:
                    data["deregistered_netuid"] = deregistered_netuid
                exact_price = locked if locked is not None else registration_price_rao
                if exact_price is not None:
                    data["registration_price_rao"] = int(exact_price)
                await _notify_progress(
                    on_progress,
                    stage="registered",
                    mode=mode,
                    netuid=netuid,
                    block=block,
                    cleanup_netuid=cleanup_netuid,
                    deregistered_netuid=deregistered_netuid,
                )
                return replace(result, message=f"Subnet {netuid} registered.", data=data)
            return None

        if queued:
            inclusion_hash = await substrate.block_hash(first)
            cleanup_netuid = deregistered_netuid or await _cleanup_netuid(substrate, inclusion_hash)
            await _notify_progress(
                on_progress,
                stage="queued",
                block=queued_at,
                cleanup_netuid=cleanup_netuid,
                deregistered_netuid=deregistered_netuid,
            )

        # Cover blocks produced while the receipt was finalizing before opening
        # the live subscription. Each live head then closes any subscription race
        # by scanning every height since the last one observed.
        head = await substrate.block_number()
        for block in range(first, head + 1):
            completed = await scan(block)
            last_scanned = block
            if completed is not None:
                return completed

        async for update in substrate.blocks():
            header = update.get("header") or {}
            block = int(header["number"])
            for height in range(last_scanned + 1, block + 1):
                completed = await scan(height)
                last_scanned = height
                if completed is not None:
                    return completed
            await _notify_progress(
                on_progress,
                stage="waiting",
                block=block,
                blocks_since_call=max(0, block - (queued_at if queued_at is not None else first)),
                cleanup_netuid=cleanup_netuid,
                deregistered_netuid=deregistered_netuid,
            )
        raise ChainError("block subscription ended before the queued subnet was registered")

    return await asyncio.wait_for(wait(), timeout) if timeout else await wait()


def _pure_created_data(result: ExtrinsicResult) -> dict[str, Any]:
    """The spawned account and creation coordinates of a ``create_pure_proxy``.

    The chain only reports the derived pure address through the
    ``Proxy.PureCreated`` event, and ``kill_pure`` later demands the creation
    block height and extrinsic index — so all three are captured here, where
    the submission receipt still has them.
    """
    data: dict[str, Any] = {}
    attributes = _find_event(result.events, "Proxy", "PureCreated")
    if isinstance(attributes, dict):
        if attributes.get("pure") is not None:
            data["pure_proxy"] = str(attributes["pure"])
        if attributes.get("who") is not None:
            data["spawner"] = str(attributes["who"])
    if result.extrinsic_id:
        height, _, ext_index = result.extrinsic_id.partition("-")
        try:
            data["height"] = int(height)
            data["ext_index"] = int(ext_index)
        except ValueError:
            pass  # cosmetic identifier in an unexpected shape
    return data


def _gamma_minted_data(result: ExtrinsicResult) -> dict[str, Any]:
    """What a mint credited, from its ``GammaMinted`` event.

    Nothing while the mint has not run: submitted without waiting, or a multisig
    approval short of its threshold.
    """
    attributes = _find_event(result.events, "SubtensorModule", "GammaMinted")
    if not isinstance(attributes, dict):
        return {}
    cap = attributes["daily_spend_cap"]
    alpha = Balance.from_rao(int(attributes["alpha"]), int(attributes["netuid"]))
    return {
        "minted": {
            "hotkey_ss58": str(attributes["hotkey"]),
            "daily_spend_cap_gamma": None if cap is None else gamma_from_units(cap),
            "alpha_burned": format(alpha.decimal, "f"),
            "tao_value": format(Balance.from_rao(int(attributes["value"])).decimal, "f"),
            "gamma": gamma_from_units(attributes["gamma"]),
        }
    }


class Executor:
    def __init__(self, substrate: Substrate, policy: Optional[Policy] = None):
        self.substrate = substrate
        self.policy = policy

    @staticmethod
    def _public_keypair(wallet: WalletLike, signer: str):
        """The signer's public keypair — enough to address and to estimate fees,
        without unlocking the private coldkey."""
        return public_view(wallet, signer)

    # Policy: the one enforcement point ---------------------------------------
    #
    # Every path that can reach the chain funnels its policy decision through
    # these helpers, so a new Policy rule is honored everywhere or nowhere.

    def _active_policy(self, policy: Optional[Policy]) -> Optional[Policy]:
        """The call-level override, else the client-wide policy."""
        return policy or self.policy

    @staticmethod
    def _setup_reserve(extras: Optional[dict]) -> Balance:
        extras = extras or {}
        return Balance.from_rao(
            int(extras.get("hashed_registration_max_deposit_rao", 0))
            + int(extras.get("protected_pure_registration_deposit_rao", 0))
            + int(extras.get("sender_auto_register_deposit_rao", 0))
        )

    async def _use_shield(self, intent, call, shielded: bool | None) -> bool:
        from ._policy import evaluate_policy

        default = (
            shielded is None
            and not intent.semantic_intent().mev_shield_required
            and await registration_shield_default(self.substrate, call)
        )
        return evaluate_policy(
            "transaction.execution",
            {
                "shielded": shielded,
                "shield_default": default,
                "shield_required": intent.semantic_intent().mev_shield_required,
                "force_required": True,
            },
        )["shielded"]

    async def _quote_submission(
        self,
        preview,
        intent,
        wallet,
        call,
        *,
        shielded,
        period,
        carrier_real=None,
        carrier_proxy_type=None,
    ):
        """Price both signed transactions before approval, without opening keys."""
        inner_fee = preview.estimated_fee
        if inner_fee is None:
            try:
                inner_fee = await self.substrate.estimate_fee(
                    call, self._public_keypair(wallet, intent.signer), period=period
                )
            except Exception as error:
                preview.warnings.append(f"could not estimate fee: {error}")
        carrier_fee = None
        if shielded:
            try:
                carrier_fee = await estimate_shielded_carrier_fee(
                    self.substrate,
                    self._public_keypair(wallet, intent.signer),
                    call,
                    period=period,
                    carrier_real=carrier_real,
                    carrier_proxy_type=carrier_proxy_type,
                )
            except Exception as error:
                if f"{MAX_SHIELDED_CIPHERTEXT_BYTES}-byte carrier limit" in str(error):
                    preview.blocks.append(str(error))
                else:
                    preview.warnings.append(f"could not estimate MEV-shield carrier fee: {error}")
                    if preview.required_free is not None:
                        preview.blocks.append(
                            "could not verify free TAO for the shielded call plus its carrier fee; "
                            f"refusing to risk a post-carrier reserve shortfall ({error})"
                        )
            else:
                signer_address = self._public_keypair(wallet, intent.signer).ss58_address
                # Pin consent, AccountPolicy, and free-balance reads to one head so
                # a mid-preview revoke/migration cannot mix states across blocks.
                fee_pin = None if carrier_real is None else await self.substrate.block_hash()
                carrier_payer = (
                    signer_address
                    if carrier_real is None
                    else await shield_carrier_fee_payer(
                        self.substrate,
                        real=carrier_real,
                        delegate=signer_address,
                        block_hash=fee_pin,
                    )
                )
                if carrier_real is not None:
                    preview.facts.append(
                        (
                            "Shield carrier",
                            f"Proxy.proxy as {carrier_real}; carrier fee paid by {carrier_payer}",
                        )
                    )
                if carrier_payer != signer_address:
                    # RealPaysFee: the real, not the signer, pays the carrier.
                    account = await self.substrate.query(
                        "System", "Account", [carrier_payer], block_hash=fee_pin
                    )
                    real_free = Balance.from_rao(
                        int(((account or {}).get("data") or {}).get("free") or 0)
                    )
                    if preview.required_free is not None:
                        combined = preview.required_free + carrier_fee
                        if preview.required_free <= real_free < combined:
                            preview.blocks.append(
                                f"free TAO of {carrier_payer} ({real_free}) covers the inner call "
                                f"reserve ({preview.required_free}) but not that reserve plus the "
                                f"MEV-shield carrier fee (~{combined}) it pays under RealPaysFee"
                            )
                        elif real_free < combined:
                            preview.blocks.append(
                                f"free TAO of {carrier_payer} ({real_free}) cannot cover the "
                                f"inner call reserve plus MEV-shield carrier fee (~{combined}) "
                                "it pays under RealPaysFee"
                            )
                        preview.required_free = combined
                    elif real_free < carrier_fee:
                        preview.blocks.append(
                            f"free TAO of {carrier_payer} ({real_free}) cannot cover the "
                            f"MEV-shield carrier fee (~{carrier_fee}) it pays under RealPaysFee"
                        )
                elif preview.required_free is not None:
                    if preview.available_free is None:
                        account = await self.substrate.query("System", "Account", [signer_address])
                        preview.available_free = Balance.from_rao(
                            int(((account or {}).get("data") or {}).get("free") or 0)
                        )
                    combined = preview.required_free + carrier_fee
                    if preview.required_free <= preview.available_free < combined:
                        preview.blocks.append(
                            f"free TAO ({preview.available_free}) covers the inner call "
                            f"reserve ({preview.required_free}) but not that reserve plus the "
                            f"MEV-shield carrier fee (~{combined})"
                        )
                    preview.required_free = combined
            preview.estimated_fee = (
                inner_fee + carrier_fee
                if inner_fee is not None and carrier_fee is not None
                else None
            )
            preview.facts.extend(
                [
                    (
                        "Inner transaction fee (estimated)",
                        str(inner_fee) if inner_fee is not None else "unavailable",
                    ),
                    (
                        "Shield carrier fee (estimated)",
                        str(carrier_fee) if carrier_fee is not None else "unavailable",
                    ),
                    (
                        "Total transaction fee (estimated)",
                        str(preview.estimated_fee)
                        if preview.estimated_fee is not None
                        else "unavailable",
                    ),
                ]
            )
        else:
            preview.estimated_fee = inner_fee

    def _violations(
        self, intent: Intent, fee: Any, policy: Optional[Policy], extras: Optional[dict] = None
    ) -> list[str]:
        active = self._active_policy(policy)
        return (
            active.check(intent, fee, additional_spend=self._setup_reserve(extras))
            if active
            else []
        )

    def _enforce(
        self,
        intent: Intent,
        fee: Any,
        policy: Optional[Policy],
        blocks: Optional[list[str]] = None,
        extras: Optional[dict] = None,
    ) -> None:
        violations = self._violations(intent, fee, policy, extras)
        violations.extend(blocks or [])
        if violations:
            raise PolicyError(violations)

    def _enforce_raw_call(self, policy: Optional[Policy]) -> None:
        active = self._active_policy(policy)
        violations = active.check_raw_call() if active else []
        if violations:
            raise PolicyError(violations)

    async def preflight(
        self,
        intent: Intent,
        wallet: WalletLike,
        *,
        proxy_for: Optional[str] = None,
        proxy_type: Optional[str] = None,
        shielded: bool | None = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        proxied_carrier: bool = False,
    ) -> IntentPreflight:
        """Preview intent state against its actual dispatch origin and fee payer.

        ``estimated_fee`` covers the selected route, including both the inner
        transaction and carrier when Shield is selected. Intents with their
        own fee model (root claim, registration) supply the inner quote;
        for everything else the composed call is priced via payment info
        (best-effort — a failed estimate leaves the field None).
        ``proxied_carrier`` follows :meth:`submit_shielded`.
        """
        _carrier_options(proxied_carrier, proxy_for, proxy_type, intent=intent)
        wallet = as_wallet(wallet)
        proxy_for = await account_for_read(self.substrate, proxy_for)
        intent = await _coerce_addresses(self.substrate, intent)
        call, extras = await _compose_intent_call(
            self.substrate,
            intent,
            wallet,
            proxy_for=proxy_for,
            proxy_type=proxy_type,
        )
        route = await self._use_shield(intent, call, shielded)
        if route:
            extras = await _with_shield_carrier_deposit_extras(
                self.substrate, wallet, intent, extras
            )
        signing_period = (
            MEV_SHIELD_ERA_PERIOD if route and period in (None, DEFAULT_ERA_PERIOD) else period
        )
        preview = await self._preflight(
            intent,
            wallet,
            proxy_for=proxy_for,
            proxy_type=proxy_type,
            call=call,
            extras=extras,
            period=signing_period,
        )
        await self._quote_submission(
            preview,
            intent,
            wallet,
            call,
            shielded=route,
            period=signing_period,
            **_carrier_options(proxied_carrier, proxy_for, proxy_type),
        )
        return preview

    async def _preflight(
        self,
        intent: Intent,
        wallet: WalletLike,
        *,
        proxy_for: Optional[str] = None,
        proxy_type: Optional[str] = None,
        call: Any = None,
        extras: Optional[dict] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
    ) -> IntentPreflight:
        wallet = as_wallet(wallet)
        proxy_for = await account_for_read(self.substrate, proxy_for)
        intent = await _coerce_addresses(self.substrate, intent)
        if call is None:
            call, extras = await _compose_intent_call(
                self.substrate,
                intent,
                wallet,
                proxy_for=proxy_for,
                proxy_type=proxy_type,
            )
        dispatch_origin, fee_payer = _intent_accounts(
            self.substrate,
            intent,
            wallet,
            proxy_for,
        )
        prepared, recipients = await prepare_recipient_intent(
            self.substrate, intent.semantic_intent()
        )
        # Wrappers own their preview; ordinary intents must receive chain
        # addresses for state queries without changing the stored user input.
        preview_intent = prepared if intent.semantic_intent() is intent else intent
        preview = await preview_intent.preflight(
            cast(
                Substrate,
                _FeePeriodView(self.substrate, period, self._public_keypair(wallet, intent.signer)),
            ),
            dispatch_origin,
            fee_payer,
            call=call,
        )
        preview.registration_sponsorship = registration_sponsorship_quote(
            extras or {}, dispatch_origin
        )
        preview.account_registration = await contains_account_registration(self.substrate, call)
        for recipient in recipients.values():
            preview.effects = [
                effect.replace(recipient.account, recipient.address) for effect in preview.effects
            ]
        maximum = Balance.from_rao(
            int((extras or {}).get("hashed_registration_max_deposit_rao", 0))
        )
        if maximum.rao:
            preview.facts.append(
                ("Account setup reserve (maximum, permanently locked if needed)", str(maximum))
            )
            if not (extras or {}).get("hashed_registration"):
                preview.effects.insert(
                    0, "recipient is already set up; no new reserve unless chain state rolls back"
                )
        sender_dep_rao = int((extras or {}).get("sender_auto_register_deposit_rao", 0))
        fee_payer_id = bytes(ss58_decode(fee_payer))
        dispatch_origin_id = bytes(ss58_decode(dispatch_origin))
        if sender_dep_rao > 0:
            sender_dep = Balance.from_rao(sender_dep_rao)
            preview.effects.insert(
                0,
                f"auto-register sender on first spend and permanently reserve {sender_dep}",
            )
            preview.facts.append(
                ("First-spend sender registration reserve (permanent)", str(sender_dep))
            )
            account = await self.substrate.query("System", "Account", [fee_payer])
            data = (account or {}).get("data") or {}
            free = int(data.get("free", 0))
            frozen = int(data.get("frozen", 0))
            minimum = int(await self.substrate.constant("Balances", "ExistentialDeposit") or 0)
            base_required = (
                preview.required_free.rao
                if preview.required_free is not None and fee_payer_id == dispatch_origin_id
                else 0
            )
            required = max(base_required + sender_dep_rao, sender_dep_rao + max(frozen, minimum))
            preview.required_free = Balance.from_rao(required)
            preview.available_free = Balance.from_rao(free)
            if free < required:
                preview.blocks.append(
                    "insufficient spendable balance for first-spend account registration reserve "
                    f"({sender_dep})"
                )
        if extras and "hashed_registration_deposit_rao" in extras:
            deposit = Balance.from_rao(extras["hashed_registration_deposit_rao"])
            preview.effects.insert(
                0, f"set up recipient and permanently reserve {deposit} from the sender"
            )
            preview.facts.append(("Account setup reserve", str(deposit)))
            # Existing intent-specific quotes may have priced only the
            # semantic call. Reprice the complete setup batch.
            preview.estimated_fee = None
            if preview.required_free is not None:
                preview.required_free += deposit
            if prepared.op in ("transfer", "transfer_all"):
                # Quote the whole batch before unlocking a signer. The runtime
                # transfer_all remains after registration, so it sweeps only
                # the remainder after reserving setup and charging the fee.
                account = await self.substrate.query("System", "Account", [dispatch_origin])
                data = (account or {}).get("data") or {}
                free = int(data.get("free", 0))
                frozen = int(data.get("frozen", 0))
                # The new reserve keeps a Balances consumer even when the
                # sender requested allow-death, so ED must remain funded.
                minimum = int(await self.substrate.constant("Balances", "ExistentialDeposit") or 0)
                try:
                    fee = await self.substrate.estimate_fee(
                        call, self._public_keypair(wallet, intent.signer), period=period
                    )
                except Exception as error:
                    preview.blocks.append(
                        f"could not quote first-payment fee before account setup: {error}"
                    )
                else:
                    spend = prepared.spend()
                    amount = spend.rao if isinstance(spend, Balance) else 0
                    own_sender_dep = sender_dep_rao if fee_payer_id == dispatch_origin_id else 0
                    affordability = evaluate_policy(
                        "financial.affordability",
                        {
                            "spends": [{"account": dispatch_origin, "amount": amount}],
                            "charges": [
                                {"account": dispatch_origin, "amount": deposit.rao},
                                {"account": dispatch_origin, "amount": own_sender_dep},
                                {"account": dispatch_origin, "amount": fee.rao},
                            ],
                            "floors": [
                                {"account": dispatch_origin, "minimum": minimum, "frozen": frozen}
                            ],
                            "free": {dispatch_origin: free},
                        },
                    )["required"][0]
                    preview.required_free = Balance.from_rao(int(affordability["amount"]))
                    preview.available_free = Balance.from_rao(free)
                    preview.estimated_fee = fee
                    if not affordability["affordable"]:
                        preview.blocks.append(
                            "insufficient spendable balance for payment, account setup reserve "
                            "and transaction fee"
                        )
        if extras and "protected_pure_registration_deposit_rao" in extras:
            deposit = Balance.from_rao(extras["protected_pure_registration_deposit_rao"])
            refundable = Balance.from_rao(extras["pure_proxy_deposit_rao"])
            preview.effects.append(
                f"authorize a permanent reserve of {deposit} when protected pure-proxy "
                "creation executes; "
                "killing the proxy does not refund this registration reserve"
            )
            preview.facts.extend(
                [
                    ("Authorized pure-proxy registration reserve (permanent)", str(deposit)),
                    ("Authorized pure-proxy deposit (refundable on kill)", str(refundable)),
                ]
            )
        if extras and (
            "protected_pure_registration_deposit_rao" in extras or extras.get("multisig_approvals")
        ):
            try:
                fee = await self.substrate.estimate_fee(
                    call, self._public_keypair(wallet, intent.signer), period=period
                )
                minimum = int(await self.substrate.constant("Balances", "ExistentialDeposit") or 0)
                spend = intent.semantic_intent().origin_spend()
                preview.estimated_fee = fee
                # Proxy and multisig origins pay their reserves, while the
                # outer signer pays transaction fees even if it owes no reserve.
                # Aggregate by AccountId so SS58 prefixes cannot split one
                # account's balance obligations into separate checks.
                fee_payer_id = bytes(ss58_decode(fee_payer))
                dispatch_origin_id = bytes(ss58_decode(dispatch_origin))
                reserve_charges: list[dict] = []
                payers: dict[bytes, str] = {}
                for payer, reserve in extras.get("pure_proxy_reserves", {}).items():
                    payer_id = bytes(ss58_decode(payer))
                    reserve_charges.append({"account": payer_id.hex(), "amount": int(reserve)})
                    payers[payer_id] = payer
                approval_deposit = 0
                for approval in extras.get("multisig_approvals", []):
                    payer = approval["payer"]
                    payer_id = bytes(ss58_decode(payer))
                    reserve = (
                        await multisig_deposit_rao(self.substrate, approval["threshold"])
                        if approval["opening"] and approval["threshold"] >= 2
                        else 0
                    )
                    approval_deposit += reserve
                    reserve_charges.append({"account": payer_id.hex(), "amount": reserve})
                    payers[payer_id] = payer
                if approval_deposit:
                    preview.facts.append(
                        (
                            "Multisig approval reserve (refundable)",
                            str(Balance.from_rao(approval_deposit)),
                        )
                    )
                reserve_charges.append(
                    {"account": fee_payer_id.hex(), "amount": sender_dep_rao + fee.rao}
                )
                payers[fee_payer_id] = fee_payer
                free_by_account: dict[str, int] = {}
                floors = []
                for payer_id, payer in payers.items():
                    account = await self.substrate.query("System", "Account", [payer])
                    data = (account or {}).get("data") or {}
                    free_by_account[payer_id.hex()] = int(data.get("free", 0))
                    floors.append(
                        {
                            "account": payer_id.hex(),
                            "minimum": minimum,
                            "frozen": int(data.get("frozen", 0)),
                        }
                    )
                spends = []
                if dispatch_origin_id in payers:
                    spends = [
                        {
                            "account": dispatch_origin_id.hex(),
                            "amount": spend.rao if isinstance(spend, Balance) else 0,
                        },
                        {"account": dispatch_origin_id.hex(), "amount": maximum.rao},
                    ]
                affordability = evaluate_policy(
                    "financial.affordability",
                    {
                        "spends": spends,
                        "charges": reserve_charges,
                        "floors": floors,
                        "free": free_by_account,
                    },
                )
                for requirement in affordability["required"]:
                    required = Balance.from_rao(int(requirement["amount"]))
                    free = Balance.from_rao(int(requirement["available"]))
                    if requirement["account"] == fee_payer_id.hex():
                        preview.required_free = max(preview.required_free or required, required)
                        preview.available_free = free
                    if not requirement["affordable"]:
                        preview.blocks.append(
                            "insufficient spendable balance for account reserves, "
                            "payment and transaction fee"
                        )
            except Exception as error:
                preview.blocks.append(
                    f"could not quote account reserves and transaction fee: {error}"
                )
        return preview

    async def plan(
        self,
        intent: Intent,
        wallet: WalletLike,
        *,
        policy: Optional[Policy] = None,
        proxy_for: Optional[str] = None,
        proxy_type: Optional[str] = None,
        shielded: bool | None = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        proxied_carrier: bool = False,
    ) -> Plan:
        """Dry-run: select the route, quote its total fee, and check policy.

        ``shielded`` and ``period`` follow :meth:`execute`; the fee includes
        both transactions for Shield. No private keys are needed.

        ``proxy_for`` switches to proxy signing: the call is wrapped in
        ``Proxy.proxy(real=proxy_for)`` so it dispatches with that account's
        origin. The effective dispatch account (the direct signer or saved
        multisig) must be a registered proxy of ``proxy_for``. ``proxy_type``
        optionally forces the exact proxy type to match (``force_proxy_type``).

        ``proxied_carrier`` follows :meth:`submit_shielded` and only affects a
        shielded route: the carrier fee is quoted with its proxy wrapper and
        checked against the account that pays it.
        """
        _carrier_options(proxied_carrier, proxy_for, proxy_type, intent=intent)
        wallet = as_wallet(wallet)
        proxy_for = await account_for_read(self.substrate, proxy_for)
        intent = await _coerce_addresses(self.substrate, intent)
        call, extras = await _compose_intent_call(
            self.substrate,
            intent,
            wallet,
            proxy_for=proxy_for,
            proxy_type=proxy_type,
        )
        _origin, signer_address = _intent_accounts(self.substrate, intent, wallet, proxy_for)
        route = await self._use_shield(intent, call, shielded)
        if route:
            extras = await _with_shield_carrier_deposit_extras(
                self.substrate, wallet, intent, extras
            )
        signing_period = (
            MEV_SHIELD_ERA_PERIOD if route and period in (None, DEFAULT_ERA_PERIOD) else period
        )
        preflight = await self._preflight(
            intent,
            wallet,
            proxy_for=proxy_for,
            call=call,
            extras=extras,
            period=signing_period,
        )
        await self._quote_submission(
            preflight,
            intent,
            wallet,
            call,
            shielded=route,
            period=signing_period,
            **_carrier_options(proxied_carrier, proxy_for, proxy_type),
        )
        warnings: list[str] = list(preflight.warnings)
        if intent.signer == "hotkey" and proxy_for is None and charges_coldkey_fee(call):
            warnings.append(COLDKEY_FEE_WARNING)
        fee = preflight.estimated_fee

        effects = list(preflight.effects)
        if proxy_for is not None:
            effects.append(f"dispatched via proxy as {proxy_for} (signed by {signer_address})")
        effects.extend(
            f"shield carrier: {value}"
            for label, value in preflight.facts
            if label == "Shield carrier"
        )
        violations = self._violations(intent, fee, policy, extras)
        violations.extend(preflight.blocks)

        spend = intent.semantic_intent().spend()
        if spend is not UNBOUNDED and self._setup_reserve(extras).rao:
            spend = (spend or Balance.from_rao(0)) + self._setup_reserve(extras)
        return Plan(
            op=intent.op,
            summary=intent.summary(),
            signer=intent.signer,
            signer_address=signer_address,
            fee=fee,
            effects=effects,
            warnings=warnings,
            violations=violations,
            call=call,
            extras=extras,
            spend=spend,
            args={k: v for k, v in intent.to_dict().items() if k != "op"},
            preview=dict(preflight.preview),
            shielded=route,
        )

    async def execute(
        self,
        intent: Intent,
        wallet: WalletLike,
        *,
        policy: Optional[Policy] = None,
        proxy_for: Optional[str] = None,
        proxy_type: Optional[str] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
        retries: int = 0,
        wait_for_registration: bool = True,
        registration_timeout: Optional[float] = None,
        on_progress: Any = None,
        max_registration_deposit: Balance | None = None,
        on_registration_sponsorship: RegistrationSponsorshipCallback | None = None,
        shielded: bool | None = None,
        proxied_carrier: bool = False,
    ) -> ExtrinsicResult:
        """Plan, then sign and submit. Raises ``PolicyError`` if the plan violates
        policy. (To preview without submitting, call ``plan`` instead.)

        With ``proxy_for``, the direct signer or saved multisig dispatches a
        ``Proxy.proxy`` wrapper as ``proxy_for`` — the real account's key never
        touches this machine (see ``plan``).

        ``retries`` resubmits (up to that many extra times, one block apart) when
        the transaction pool rejects with a transient error such as a nonce race
        or "priority is too low". Chain-side dispatch failures are never retried —
        they would fail identically.

        Intents with ``mev_shield_required`` (collateral AMM buys) are redirected
        to :meth:`submit_shielded`; they cannot be submitted in the clear.
        Account registration defaults to Shield when the network provides it.
        ``shielded=False`` opts out; ``shielded=True`` requires Shield without
        public fallback. Other intents retain their existing SDK defaults.
        ``proxied_carrier=True`` (requires ``proxy_for``) wraps the Shield
        carrier in ``Proxy.proxy`` too when the route is shielded (see
        :meth:`submit_shielded`); it has no effect on a clear submission.

        ``register_subnet`` has a second completion boundary: when subnet
        capacity is full the successful extrinsic queues behind multi-block
        dissolution. By default execute waits for the matching ``NetworkAdded``
        event and returns its netuid. Set ``wait_for_registration=False`` to
        return the queue receipt instead. ``registration_timeout`` and the
        optional ``on_progress(dict)`` callback apply only to that wait.

        Automatic recipient registration requires explicit sponsorship consent
        before requesting a signature. Set ``max_registration_deposit`` to a
        native TAO ``Balance`` cap, or supply ``on_registration_sponsorship``
        returning exactly ``True`` for the current quote. The deposit remains
        permanently reserved from the sender, separate from payment and fees.
        When both are given, the callback cannot override the cap.
        """
        validate_registration_deposit_limit(max_registration_deposit)
        _carrier_options(proxied_carrier, proxy_for, proxy_type, intent=intent)
        proxy_for = await account_for_read(self.substrate, proxy_for)
        if intent.semantic_intent().mev_shield_required or shielded is True:
            return await self.submit_shielded(
                intent,
                wallet,
                policy=policy,
                proxy_for=proxy_for,
                proxy_type=proxy_type,
                **({"proxied_carrier": True} if proxied_carrier else {}),
                period=MEV_SHIELD_ERA_PERIOD
                if period in (None, DEFAULT_ERA_PERIOD)
                else int(period),
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
                wait_for_registration=wait_for_registration,
                registration_timeout=registration_timeout,
                on_progress=on_progress,
                max_registration_deposit=max_registration_deposit,
                on_registration_sponsorship=on_registration_sponsorship,
            )
        plan = await self.plan(
            intent,
            wallet,
            policy=policy,
            proxy_for=proxy_for,
            proxy_type=proxy_type,
            shielded=shielded,
            period=period,
            proxied_carrier=proxied_carrier,
        )
        if not plan.ok:
            raise PolicyError(plan.violations)

        if plan.shielded:
            return await self._submit_shielded_prepared(
                intent,
                as_wallet(wallet),
                plan.call,
                plan.extras,
                policy=policy,
                proxy_for=proxy_for,
                period=MEV_SHIELD_ERA_PERIOD
                if period in (None, DEFAULT_ERA_PERIOD)
                else int(period),
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
                wait_for_registration=wait_for_registration,
                registration_timeout=registration_timeout,
                on_progress=on_progress,
                max_registration_deposit=max_registration_deposit,
                on_registration_sponsorship=on_registration_sponsorship,
                expected_signer_address=plan.signer_address,
                **_carrier_options(proxied_carrier, proxy_for, proxy_type),
            )

        await authorize_registration_sponsorship(
            plan.extras,
            plan.signer_address,
            max_registration_deposit=max_registration_deposit,
            on_registration_sponsorship=on_registration_sponsorship,
        )

        keypair = resolve_signer(wallet, intent.signer)
        _require_planned_signer(keypair, plan.signer_address)
        attempts = max(0, int(retries)) + 1
        for attempt in range(attempts):
            result = await self.substrate.submit(
                plan.call,
                keypair,
                period=period,
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
            )
            if result.success or attempt == attempts - 1 or not _is_transient(result):
                break
            # One block, as the chain measures it (0.25s on fast-blocks localnets).
            await asyncio.sleep(await self.substrate.block_time())
        # Defense for backends that mark ExtrinsicSuccess without decoding
        # nested Sudo/Proxy/Multisig Results (e.g. in-memory fakes). The RPC
        # path already fails these in resolve_outcome.
        result = _with_nested_dispatch_failure(result)
        if result.success:
            data = dict(result.data)
            semantic_intent = await _coerce_addresses(self.substrate, intent.semantic_intent())
            if semantic_intent.op == "create_pure_proxy":
                data.update(_pure_created_data(result))
            if semantic_intent.op in ("mint_gamma", "mint_gamma_with_stake"):
                data.update(_gamma_minted_data(result))
            data.update(plan.extras)
            if data != result.data:
                result = replace(result, data=data)
        if (
            result.success
            and semantic_intent.op == "register_subnet"
            and wait_for_registration
            and (wait_for_inclusion or wait_for_finalization)
        ):
            resolved_intent = await _coerce_addresses(self.substrate, intent)
            semantic_intent = await _coerce_addresses(
                self.substrate, resolved_intent.semantic_intent()
            )
            resolved_wallet = as_wallet(wallet)
            owner, _fee_payer = _intent_accounts(
                self.substrate,
                resolved_intent,
                resolved_wallet,
                proxy_for,
            )
            origin_view = _intent_origin_view(
                self.substrate,
                resolved_intent,
                resolved_wallet,
                proxy_for,
            )
            semantic_intent, _ = await prepare_recipient_intent(self.substrate, semantic_intent)
            hotkey = semantic_intent.hotkey_address(
                origin_view, getattr(semantic_intent, "hotkey_ss58", None)
            )
            result = await _complete_subnet_registration(
                self.substrate,
                result,
                owner=owner,
                hotkey=hotkey,
                on_progress=on_progress,
                timeout=registration_timeout,
            )
        return result

    async def execute_tool(
        self, op: str, args: dict, wallet: WalletLike, **kwargs
    ) -> ExtrinsicResult:
        """Build an intent by name from a dict of args, then execute it."""
        return await self.execute(build_intent(op, args), wallet, **kwargs)

    async def submit_shielded(
        self,
        intent: Intent,
        wallet: WalletLike,
        *,
        policy: Optional[Policy] = None,
        proxy_for: Optional[str] = None,
        proxy_type: Optional[str] = None,
        proxied_carrier: bool = False,
        period: int = MEV_SHIELD_ERA_PERIOD,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = False,
        wait_for_registration: bool = True,
        registration_timeout: Optional[float] = None,
        on_progress: Any = None,
        max_registration_deposit: Balance | None = None,
        on_registration_sponsorship: RegistrationSponsorshipCallback | None = None,
    ) -> ExtrinsicResult:
        """Submit an intent MEV-shielded via the MevShield pallet.

        The intent's call is signed as an inner extrinsic (at nonce+1), encrypted
        with the chain's rotating ML-KEM-768 key (``NextKey``), and carried inside
        ``MevShield.submit_encrypted`` (signed at nonce). It stays encrypted in the
        pool until the block author decrypts and executes it, so the mempool can't
        front-run it. Policy is enforced on the intent before anything is signed;
        ``max_fee_tao`` is checked against the total estimated fee of the inner
        call and its outer carrier before either transaction is signed.

        ``proxy_for`` / ``proxy_type`` are the same as on :meth:`plan` and
        :meth:`execute`: the inner signed extrinsic is the already-composed
        call (semantic → sudo → proxy → adapter). Shield wraps that; it does
        not replace the proxy wrap.

        ``proxied_carrier=True`` (requires ``proxy_for``) also wraps the carrier
        in ``Proxy.proxy(proxy_for, proxy_type, submit_encrypted)``, so it
        dispatches as the real account. If the real has enabled ``RealPaysFee``
        for this delegate, the real pays both fees. Otherwise the delegate pays
        them, as with the default top-level carrier. The preflight checks the
        carrier fee against whichever account pays it. The chain must accept
        proxied carriers. ``Validate``, ``Weights`` and deprecated proxy types
        are not granted ``submit_encrypted``.

        Automatic registration uses the same ``max_registration_deposit`` /
        ``on_registration_sponsorship`` consent as :meth:`execute`, before
        signing either the inner transaction or its carrier.
        """
        with _confirm_no_broadcast_on_failure():
            validate_registration_deposit_limit(max_registration_deposit)
            _carrier_options(proxied_carrier, proxy_for, proxy_type, intent=intent)
            wallet = as_wallet(wallet)
            proxy_for = await account_for_read(self.substrate, proxy_for)
            intent = await _coerce_addresses(self.substrate, intent)
            call, extras = await _compose_intent_call(
                self.substrate, intent, wallet, proxy_for=proxy_for, proxy_type=proxy_type
            )
        return await self._submit_shielded_prepared(
            intent,
            wallet,
            call,
            extras,
            policy=policy,
            proxy_for=proxy_for,
            period=period,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
            wait_for_registration=wait_for_registration,
            registration_timeout=registration_timeout,
            on_progress=on_progress,
            max_registration_deposit=max_registration_deposit,
            on_registration_sponsorship=on_registration_sponsorship,
            **_carrier_options(proxied_carrier, proxy_for, proxy_type),
        )

    async def _submit_shielded_prepared(
        self,
        intent,
        wallet,
        call,
        extras,
        *,
        policy,
        proxy_for,
        period,
        wait_for_inclusion,
        wait_for_finalization,
        wait_for_registration,
        registration_timeout,
        on_progress,
        max_registration_deposit,
        on_registration_sponsorship,
        expected_signer_address=None,
        carrier_real=None,
        carrier_proxy_type=None,
    ) -> ExtrinsicResult:
        """Submit the already selected call; never rebuild after selecting its route."""
        with _confirm_no_broadcast_on_failure():
            semantic_intent = await _coerce_addresses(self.substrate, intent.semantic_intent())
            dispatch_origin, fee_payer = _intent_accounts(self.substrate, intent, wallet, proxy_for)
            extras = await _with_shield_carrier_deposit_extras(
                self.substrate, wallet, intent, extras
            )
            preflight = await self._preflight(
                intent,
                wallet,
                proxy_for=proxy_for,
                call=call,
                extras=extras,
                period=period,
            )
            await self._quote_submission(
                preflight,
                intent,
                wallet,
                call,
                shielded=True,
                period=period,
                carrier_real=carrier_real,
                carrier_proxy_type=carrier_proxy_type,
            )
            self._enforce(intent, preflight.estimated_fee, policy, preflight.blocks, extras)

            await authorize_registration_sponsorship(
                extras,
                fee_payer,
                max_registration_deposit=max_registration_deposit,
                on_registration_sponsorship=on_registration_sponsorship,
            )

            keypair = resolve_signer(wallet, intent.signer)
            _require_planned_signer(keypair, expected_signer_address or fee_payer)
        result = await self._submit_encrypted_call(
            call,
            keypair,
            extras,
            period=period,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
            carrier_real=carrier_real,
            carrier_proxy_type=carrier_proxy_type,
        )
        if result.success and semantic_intent.op == "create_pure_proxy":
            result = replace(result, data={**result.data, **_pure_created_data(result)})
        if result.success and semantic_intent.op in ("mint_gamma", "mint_gamma_with_stake"):
            result = replace(result, data={**result.data, **_gamma_minted_data(result)})
        if (
            result.success
            and semantic_intent.op == "register_subnet"
            and wait_for_registration
            and (wait_for_inclusion or wait_for_finalization)
        ):
            origin_view = _intent_origin_view(
                self.substrate,
                intent,
                wallet,
                proxy_for,
            )
            semantic_intent, _ = await prepare_recipient_intent(self.substrate, semantic_intent)
            hotkey = semantic_intent.hotkey_address(
                origin_view, getattr(semantic_intent, "hotkey_ss58", None)
            )
            result = await _complete_subnet_registration(
                self.substrate,
                result,
                owner=dispatch_origin,
                hotkey=hotkey,
                on_progress=on_progress,
                timeout=registration_timeout,
                deferred_dispatch=True,
            )
        return result

    async def _submit_encrypted_call(
        self,
        call,
        keypair,
        extras: dict,
        *,
        period: int,
        wait_for_inclusion: bool,
        wait_for_finalization: bool,
        carrier_real: Optional[str] = None,
        carrier_proxy_type: Optional[str] = None,
        expected_spec_version: Optional[int] = None,
    ) -> ExtrinsicResult:
        """Encrypt ``call`` as a shielded inner extrinsic and submit the carrier.

        ``carrier_real`` wraps the carrier in ``Proxy.proxy`` for that account
        (see :func:`compose_shield_carrier`).
        """
        try:
            return await self._submit_shielded_pair(
                call,
                keypair,
                extras,
                period=period,
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
                carrier_real=carrier_real,
                carrier_proxy_type=carrier_proxy_type,
                expected_spec_version=expected_spec_version,
            )
        finally:
            if hasattr(keypair, "shield_stage"):
                keypair.shield_stage = 0

    async def _submit_shielded_pair(
        self,
        call,
        keypair,
        extras: dict,
        *,
        period: int,
        wait_for_inclusion: bool,
        wait_for_finalization: bool,
        carrier_real: Optional[str] = None,
        carrier_proxy_type: Optional[str] = None,
        expected_spec_version: Optional[int] = None,
    ) -> ExtrinsicResult:
        address = keypair.ss58_address
        owns_pair = False
        nonce = None
        try:
            # Find a missing Shield before anything is signed.
            await self._shield_key()
            await _prepare_shielded_signer(keypair)
            inner_signer, outer_signer = keypair, keypair
            if getattr(keypair, "is_pq_migration", False):
                from .pq_migration import prepare_shielded_pq_signers

                inner_signer, outer_signer = await prepare_shielded_pq_signers(
                    self.substrate, keypair
                )
            is_hashed = is_hashed_account_key(keypair)
            snapshot = (
                await self.substrate.prepare_hashed_snapshot(
                    keypair,
                    call=call,
                    **({"reserve_nonces": True} if is_stateless_pq(keypair) else {}),
                )
                if is_hashed
                else None
            )
            owns_pair = snapshot is None or is_stateless_pq(keypair)
            nonce = (
                snapshot.nonce
                if snapshot is not None
                else await self.substrate.reserve_nonce_pair(address)
            )
            signing_options: dict[str, Any] = (
                {"hashed_signing_snapshot": snapshot}
                if snapshot is not None
                else {"shield_nonce_reserved": True}
            )
            if isinstance(call, tuple):
                call = await self.substrate.compose(call)
            if isinstance(call, CallBytes):
                if expected_spec_version is not None and call.spec_version != expected_spec_version:
                    raise ValueError(
                        f"Inner call differs from reviewed runtime specVersion "
                        f"{expected_spec_version}; regenerate and review the proposal"
                    )
                signing_options["expected_spec_version"] = call.spec_version
            elif expected_spec_version is not None:
                signing_options["expected_spec_version"] = expected_spec_version
            # The inner extrinsic must still be valid in its carrier's block.
            # Pin one best-chain era for both approvals, including across a reorg.
            best = await self.substrate.block_number()
            era_period = min(65536, max(4, 1 << (period - 1).bit_length()))
            quantum = max(1, era_period >> 12)
            era_start = best - best % quantum
            era_start_hash = await self.substrate.block_hash(era_start)
            inner_end = era_start + era_period
            _, key_expires_at = await self._shield_key()
            # Key expiries only grow, so a carrier that could not land with the
            # first key never asks anyone to approve the inner extrinsic.
            if key_expires_at - 1 < inner_end:
                inner_bytes, inner_hash = await self.substrate.sign_extrinsic(
                    call,
                    inner_signer,
                    nonce=nonce + 1,
                    period=period,
                    era_start=era_start,
                    era_start_hash=era_start_hash,
                    # The inner call follows the carrier's nonce and, for
                    # rotating accounts, its key generation.
                    hashed_generation_offset=int(snapshot is not None),
                    **signing_options,
                )
                # The key is accepted in one block only, so read it after the inner
                # approval. A person approves the carrier next: reading the key as a
                # block arrives gives that approval the whole window, when the inner
                # extrinsic outlives a carrier landing three blocks on.
                if hasattr(keypair, "shield_stage"):
                    await _next_block(self.substrate, inner_end)
                pubkey, key_expires_at = await self._shield_key()
            if key_expires_at - 1 >= inner_end:
                if owns_pair:
                    self.substrate.release_nonce_reservation(address, nonce, 2)
                message = (
                    "the shielded transaction would expire before its carrier could land; "
                    "nothing was broadcast — submit again"
                )
                return ExtrinsicResult(
                    success=False,
                    message=message,
                    error=ChainError(
                        message, "ShieldInnerExpiredBeforeBroadcast", ErrorCode.EXPIRED
                    ),
                    data={"submission_not_broadcast": True},
                )
            ciphertext = _core.encrypt_mlkem768(pubkey, inner_bytes, include_key_hash=True)
            limit = MAX_SHIELDED_CIPHERTEXT_BYTES
            if len(ciphertext) > limit:
                raise ValueError(f"encrypted transaction exceeds the {limit}-byte carrier limit")
            outer = await compose_shield_carrier(
                self.substrate,
                ciphertext,
                real=carrier_real,
                proxy_type=carrier_proxy_type,
            )
            if expected_spec_version is not None and outer.spec_version != expected_spec_version:
                raise ValueError(
                    f"Carrier runtime specVersion {outer.spec_version} differs from reviewed "
                    f"{expected_spec_version}; regenerate and review the proposal"
                )
            if (
                snapshot is not None
                and hasattr(snapshot, "block_hash")
                and keypair.crypto_type in HASHED_CRYPTO_TYPES
                and is_off_curve(keypair)
            ):
                outer_deposit = max(0, int(getattr(snapshot, "auto_register_deposit_rao", 0)))
                raw_substrate = getattr(self.substrate, "_substrate", self.substrate)
                is_sudo_key_at = getattr(raw_substrate, "_is_sudo_key_at", None)
                outer_is_sudo = False
                if callable(is_sudo_key_at):
                    is_pq = keypair.crypto_type in PQ_CRYPTO_TYPES
                    try:
                        outer_is_sudo = await is_sudo_key_at(
                            keypair.ss58_address,
                            snapshot.block_hash,
                            call=outer,
                            pq_outer_signer=is_pq,
                            rotating_pq_outer_signer=is_pq,
                        )
                    except TypeError:
                        try:
                            outer_is_sudo = await is_sudo_key_at(
                                keypair.ss58_address,
                                snapshot.block_hash,
                                call=outer,
                                pq_outer_signer=is_pq,
                            )
                        except TypeError:
                            outer_is_sudo = await is_sudo_key_at(
                                keypair.ss58_address, snapshot.block_hash, call=outer
                            )
                if not outer_is_sudo:
                    mldsa = keypair.crypto_type in PQ_CRYPTO_TYPES
                    legacy_constant = "MlDsaRegistrationDeposit" if mldsa else "RegistrationDeposit"
                    needs_auto_register = outer_deposit > 0
                    if not needs_auto_register and getattr(snapshot, "generation", 0) == 0:
                        storage = "MlDsaAccounts" if mldsa else "Accounts"
                        record = await self.substrate.query(
                            "HashedAccounts", storage, [keypair.ss58_address]
                        )
                        if (
                            record is None
                            and await self.substrate.constant(
                                "HashedAccounts", "OffCurveAutoRegister"
                            )
                            is True
                        ):
                            needs_auto_register = True
                    if needs_auto_register:
                        deposit_quote = await quote_hashed_registration_deposit(
                            self.substrate, legacy_constant, block_hash=snapshot.block_hash
                        )
                        live_deposit = max(0, int(deposit_quote.amount_rao))
                        approved_ceiling = extras.get("shield_carrier_auto_register_deposit_rao")
                        if (
                            approved_ceiling is None
                            and "sender_auto_register_deposit_rao" in extras
                        ):
                            approved_ceiling = extras["sender_auto_register_deposit_rao"]
                        if approved_ceiling is not None and live_deposit > int(approved_ceiling):
                            raise PolicyError(
                                [
                                    "sender registration deposit increased after policy approval "
                                    f"({Balance.from_rao(int(approved_ceiling))} -> "
                                    f"{Balance.from_rao(live_deposit)})"
                                ]
                            )
                        if deposit_quote.configurable:
                            bound_deposit = (
                                min(live_deposit, int(approved_ceiling))
                                if approved_ceiling is not None
                                else live_deposit
                            )
                            guard = await self.substrate.compose(
                                generated_calls.Call(
                                    "HashedAccounts",
                                    "check_registration_deposit",
                                    {"max_deposit": bound_deposit},
                                )
                            )
                            outer = await self.substrate.compose(
                                generated_calls.Utility.batch_all(calls=[guard, outer])
                            )
            if hasattr(keypair, "shield_stage"):
                keypair.shield_stage = 2
        except BaseException as error:
            if owns_pair and nonce is not None:
                self.substrate.release_nonce_reservation(address, nonce, 2)
            error.submission_not_broadcast = True
            raise
        result = await self.substrate.submit(
            outer,
            outer_signer,
            nonce=nonce,
            period=period,
            # The carrier expires with its inner extrinsic, so it cannot land without it.
            era_start=era_start,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
            shield_key_expires_at=key_expires_at,
            shield_key=pubkey,
            era_start_hash=era_start_hash,
            **signing_options,
        )
        finish_receipt = result._finish_shield_receipt
        if finish_receipt is not None:
            result = replace(result, _finish_shield_receipt=None)
        try:
            # An inclusion-only failure can be retracted. Keep the signed
            # inner nonce reserved until finality makes it safe to reuse.
            # A landed carrier (any error, including Safe Mode CallFiltered)
            # can still have its decrypted inner dispatched/succeeded, so
            # always scan for the inner before reporting failure or freeing
            # the reserved inner nonce.
            follow_inner = result.success or result.block_hash is not None
            release_inner = (
                wait_for_finalization and not follow_inner and result.block_hash is not None
            )
            if follow_inner:
                result = replace(
                    result,
                    data={
                        **result.data,
                        **extras,
                        "shielded": True,
                        "inner_extrinsic_hash": inner_hash,
                        **(
                            {"shield_carrier_real": carrier_real}
                            if carrier_real is not None
                            else {}
                        ),
                        "shield_carrier_fee_rao": result.fee.rao
                        if result.fee is not None
                        else None,
                    },
                )
            if follow_inner and (wait_for_inclusion or wait_for_finalization):
                result = await self._resolve_shielded_inner(
                    result,
                    inner_hash,
                    inner_end - 1,
                    wait_for_finalization=wait_for_finalization,
                )
                result = _with_nested_dispatch_failure(result)
                release_inner = (
                    result.error is not None and result.error.name == "ShieldInnerExpired"
                ) or result.data.get("shield_inner_expired", False)
            if owns_pair and release_inner:
                self.substrate.release_nonce_reservation(address, nonce + 1, 1)
            if result._record_shield_inner is not None:
                result = replace(result, _record_shield_inner=None)
            return result
        finally:
            if finish_receipt is not None:
                finish_receipt()

    async def _shield_key(self) -> tuple[bytes, int]:
        """The Shield's ``NextKey`` and its expiry, waiting up to two blocks for one."""
        next_key = await self.substrate.mev_next_key()
        for _ in range(2):
            if next_key:
                break
            await asyncio.sleep(await self.substrate.block_time())
            next_key = await self.substrate.mev_next_key()
        if not next_key:
            raise ChainError("MEV Shield NextKey not available; is the MevShield pallet active?")
        return next_key

    async def _await_finalized(self, height: int, subject: str, poll_interval: float) -> None:
        """Poll until ``height`` is finalized; ``subject`` names it in errors."""
        rpc_failures = 0
        for attempt in range(_SHIELDED_MAX_POLLS):
            if attempt:
                await asyncio.sleep(poll_interval)
            try:
                finalized = await asyncio.wait_for(
                    self.substrate.finalized_block_number(), timeout=max(1.0, poll_interval)
                )
            except Exception as error:
                rpc_failures += 1
                if rpc_failures >= _SHIELDED_FINALITY_RPC_RETRIES:
                    message = (
                        f"could not verify {subject} finalization after "
                        f"{_SHIELDED_FINALITY_RPC_RETRIES} consecutive finalized-head "
                        f"RPC attempts ({error})"
                    )
                    raise ChainError(message) from error
            else:
                if finalized >= height:
                    return
                rpc_failures = 0
        raise ChainError(f"{subject} did not finalize after {_SHIELDED_MAX_POLLS} polls")

    async def _resolve_shielded_inner(
        self,
        outer: ExtrinsicResult,
        inner_hash: str,
        deadline: int,
        *,
        wait_for_finalization: bool = False,
    ) -> ExtrinsicResult:
        """Follow a shielded carrier to the decrypted inner extrinsic's receipt.

        The block author decrypts ``submit_encrypted`` and includes the inner
        extrinsic as a regular extrinsic — normally in the carrier's own block.
        Scan from the carrier's block until the inner hash is found and return
        its receipt (success flag, block, extrinsic id, error) merged with the
        carrier's shield metadata and both fees. If the inner extrinsic has not appeared by
        ``deadline``, the last block of its mortal era, report the submission failed
        rather than letting the carrier's success stand in for it.
        """
        included_at = _result_block(outer)
        if included_at is None:
            return outer  # inclusion was not awaited; nothing to follow
        block = included_at
        scanned: dict[int, str] = {}
        # Bounded so a wedged node (block_hash never resolving) cannot hang the
        # follow-up forever.
        waits_left = _SHIELDED_MAX_POLLS
        while True:
            if block > deadline:
                await self._await_finalized(
                    deadline, "shielded inner expiration", await self.substrate.block_time()
                )
                # A block scanned on a fork may have been replaced by one that
                # includes the inner extrinsic; scan again from the first such
                # height, or from one that cannot be checked now.
                for height, scanned_hash in scanned.items():
                    try:
                        if await self.substrate.block_hash(height) != scanned_hash:
                            break
                    except Exception:
                        break
                else:
                    break
                waits_left -= 1
                if waits_left <= 0:
                    raise ChainError(
                        "could not determine whether the shielded inner transaction expired"
                    )
                block = height
            try:
                block_hash = await self.substrate.block_hash(block)
            except Exception:
                block_hash = None
            if not block_hash:
                # Chain head has not reached this height yet.
                waits_left -= 1
                if waits_left <= 0:
                    raise ChainError(
                        "could not determine whether the shielded inner transaction expired"
                    )
                await asyncio.sleep(await self.substrate.block_time())
                continue
            inner = await self.substrate.find_extrinsic(inner_hash, block_hash)
            if inner is not None:
                if wait_for_finalization:
                    poll_interval = await self.substrate.block_time()
                    await self._await_finalized(
                        block, f"shielded inner extrinsic at block {block}", poll_interval
                    )

                    # Finality applies to the canonical block at this height.
                    # Re-resolve after a reorg instead of returning a receipt
                    # observed on a fork before the finalized head caught up.
                    canonical_hash = None
                    canonical_hash_error: Optional[Exception] = None
                    rpc_timeout = max(0.1, poll_interval)
                    for attempt in range(_SHIELDED_FINALITY_RPC_RETRIES):
                        try:
                            canonical_hash = await asyncio.wait_for(
                                self.substrate.block_hash(block),
                                timeout=rpc_timeout,
                            )
                        except Exception as error:
                            canonical_hash_error = error
                            if attempt + 1 < _SHIELDED_FINALITY_RPC_RETRIES:
                                await asyncio.sleep(poll_interval)
                        else:
                            if canonical_hash:
                                break
                            canonical_hash_error = ChainError(
                                f"canonical block hash unavailable at finalized block {block}"
                            )
                    if not canonical_hash:
                        message = (
                            "could not verify shielded inner extrinsic finalization "
                            f"after {_SHIELDED_FINALITY_RPC_RETRIES} canonical block-hash "
                            "RPC attempts"
                        )
                        raise ChainError(message) from canonical_hash_error
                    if canonical_hash != block_hash:
                        canonical_receipt_error: Optional[Exception] = None
                        for attempt in range(_SHIELDED_FINALITY_RPC_RETRIES):
                            try:
                                inner = await asyncio.wait_for(
                                    self.substrate.find_extrinsic(inner_hash, canonical_hash),
                                    timeout=rpc_timeout,
                                )
                            except Exception as error:
                                canonical_receipt_error = error
                                if attempt + 1 < _SHIELDED_FINALITY_RPC_RETRIES:
                                    await asyncio.sleep(poll_interval)
                            else:
                                break
                        else:
                            message = (
                                "could not verify shielded inner extrinsic finalization "
                                f"after {_SHIELDED_FINALITY_RPC_RETRIES} canonical receipt "
                                "RPC attempts"
                            )
                            raise ChainError(message) from canonical_receipt_error
                        if inner is None:
                            block += 1
                            continue
                        block_hash = canonical_hash
                if outer._record_shield_inner is not None:
                    await outer._record_shield_inner(block, block_hash, wait_for_finalization)
                return replace(
                    inner,
                    fee=(
                        Balance.from_rao(inner.fee.rao + outer.fee.rao)
                        if inner.fee is not None and outer.fee is not None
                        else None
                    ),
                    data={
                        **inner.data,
                        **outer.data,
                        "shield_carrier_fee_rao": outer.fee.rao if outer.fee is not None else None,
                        "shield_inner_fee_rao": inner.fee.rao if inner.fee is not None else None,
                    },
                )
            scanned[block] = block_hash
            block += 1
        carrier_hash = outer.data.get("shield_carrier_extrinsic_hash")
        canonical_carrier_block = scanned.get(included_at)
        if carrier_hash and canonical_carrier_block != outer.block_hash:
            canonical_carrier = (
                await self.substrate.find_extrinsic(carrier_hash, canonical_carrier_block)
                if canonical_carrier_block
                else None
            )
            if canonical_carrier is None:
                message = "the Shield carrier was reorganized out before the inner era expired"
                return ExtrinsicResult(
                    success=False,
                    message=message,
                    error=ChainError(message, "ShieldCarrierReorged", ErrorCode.EXPIRED),
                    data={
                        **outer.data,
                        "shield_carrier_fee_rao": None,
                        "shield_inner_fee_rao": 0,
                        "submission_outcome_unknown": True,
                    },
                )
            outer = replace(canonical_carrier, data=outer.data)
        if not outer.success:
            return replace(
                outer,
                data={**outer.data, "shield_inner_fee_rao": 0, "shield_inner_expired": True},
            )
        message = (
            "the MEV shield accepted the encrypted submission, but the decrypted "
            f"extrinsic ({inner_hash}) was not included before its era expired"
        )
        return replace(
            outer,
            success=False,
            message=message,
            error=ChainError(message, "ShieldInnerExpired", ErrorCode.EXPIRED),
            data={
                **outer.data,
                "shield_carrier_fee_rao": outer.fee.rao if outer.fee is not None else None,
                "shield_inner_fee_rao": 0,
            },
        )

    async def submit_call(
        self,
        call,
        wallet: WalletLike,
        *,
        signer: str = "coldkey",
        policy: Optional[Policy] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
        shielded: bool | None = None,
        carrier_real: Optional[str] = None,
        carrier_proxy_type: Optional[str] = None,
    ) -> ExtrinsicResult:
        """Escape hatch: sign and submit a generated raw call with no intent wrapper.

        ``call`` is any builder from ``bittensor.calls`` (every extrinsic the chain
        exposes, including ones no intent wraps). There is no plan/preview, so an
        active policy cannot bound the spend — raw calls are refused unless the
        policy sets ``allow_raw_calls=True``. No policy means no restriction,
        exactly as for intents. Account registration defaults to Shield when
        available. ``shielded=False`` opts out; ``shielded=True`` requires it
        without public fallback, like :meth:`submit_shielded`.

        ``carrier_real`` wraps the Shield carrier in ``Proxy.proxy(carrier_real,
        carrier_proxy_type, submit_encrypted)``; ``call`` should already be the
        matching ``Proxy.proxy`` for that account. It requires ``shielded=True``.
        """
        self._enforce_raw_call(policy)
        if carrier_real is None and carrier_proxy_type is not None:
            raise ValueError("carrier_proxy_type requires carrier_real")
        if carrier_real is not None and shielded is not True:
            raise ValueError("carrier_real requires shielded=True: it wraps the Shield carrier")
        composed = await self.substrate.compose(call)
        if await burned_registration_requires_shield(self.substrate, composed):
            if shielded is False:
                raise ValueError("burned registration must be submitted MEV-shielded")
            shielded = True
        if shielded is None:
            shielded = await registration_shield_default(self.substrate, composed)
        keypair = resolve_signer(wallet, signer)
        if shielded:
            era = MEV_SHIELD_ERA_PERIOD if period in (None, DEFAULT_ERA_PERIOD) else int(period)
            return await self._submit_encrypted_call(
                composed,
                keypair,
                {},
                period=era,
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
                carrier_real=carrier_real,
                carrier_proxy_type=carrier_proxy_type,
            )
        return await self.substrate.submit(
            composed,
            keypair,
            period=period,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
        )

    async def prepare_call(
        self,
        call,
        *,
        address: str,
        crypto_type: int = 1,
        nonce: Optional[int] = None,
        period: Optional[int] = DEFAULT_ERA_PERIOD,
        tip: int = 0,
        metadata_hash: Optional[bytes] = None,
        pq_migration: bool = False,
    ) -> UnsignedExtrinsic:
        """Build an unsigned extrinsic for signing somewhere else entirely.

        The first half of the offline flow (QR / air-gapped vault / hardware
        device on another machine): no key material is needed, only the
        signing account's ``address``. ``call`` is a generated call builder
        (``bittensor.calls``) or an already-composed call — a ``Plan.call``
        from :meth:`plan` works, so intents can be prepared too.

        Hand the resulting payload to the external signer, then submit its
        signature with :meth:`submit_signature`. Mortal eras are the deadline:
        with the default period the signature must come back within ~64
        blocks; pass a longer ``period`` (or ``None`` for an immortal
        extrinsic) when the round-trip is slower than that.
        """
        composed = call if hasattr(call, "data") else await self.substrate.compose(call)
        return await self.substrate.prepare(
            composed,
            address=address,
            crypto_type=crypto_type,
            nonce=nonce,
            period=period,
            tip=tip,
            metadata_hash=metadata_hash,
            pq_migration=pq_migration,
        )

    async def submit_signature(
        self,
        unsigned: UnsignedExtrinsic,
        signature: bytes | str,
        *,
        policy: Optional[Policy] = None,
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = True,
    ) -> ExtrinsicResult:
        """Submit an externally-produced signature for a prepared extrinsic.

        The second half of the offline flow. Policy-gated like
        :meth:`submit_call`: the prepared call is opaque bytes, so an active
        policy must allow raw calls for this to pass.
        """
        self._enforce_raw_call(policy)
        return await self.substrate.submit_signature(
            unsigned,
            signature,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
        )

    def tools(self) -> list[dict]:
        """The machine-readable catalog of every executable operation."""
        return list_tools()
