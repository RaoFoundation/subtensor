"""Shared multisig helpers for call submission and pending-op inspection."""

from __future__ import annotations

import asyncio
import contextlib
import json
import re
import shlex
from hashlib import blake2b
from pathlib import Path
from typing import Any, Optional

from .. import config as cfg
from .. import wallets
from .._generated import storage as st
from .._transport.codec import multisig_account
from ..account_mode import validate_account_mode
from ..hashed import compose_decoded
from ..receiving import is_receiving_address, parse_recipient
from ..result import ChainError, ExtrinsicResult
from ..wallets import is_bittensor_address
from .wallet_addresses import public_key_from_file

# One or more commas and/or whitespace between signatory refs
# (``a,b``, ``a, b``, ``a b``, ``a, b c``).
_SIGNATORY_SEP = re.compile(r"[,\s]+")
_EXTERNAL_BACKENDS = frozenset({"vault", "ledger", "extension"})
SIGNATORY_BACKENDS = frozenset({"wallet"}) | _EXTERNAL_BACKENDS


def split_signatory_refs(raw: str) -> list[str]:
    """Split a signatory list into individual refs.

    Each token is an ss58 address, address-book name, or local wallet name.
    Accepts comma-separated, space-separated, or mixed input.
    """
    text = raw.strip()
    if not text:
        return []
    return [part for part in _SIGNATORY_SEP.split(text) if part]


def collect_signatory_refs(
    signatories: Optional[str] = None,
    signatory: Optional[list[str]] = None,
) -> list[str]:
    """Merge ``--signatories`` and repeated ``--signatory`` into unique refs."""
    refs: list[str] = []
    if signatories:
        refs.extend(split_signatory_refs(signatories))
    if signatory:
        for item in signatory:
            refs.extend(split_signatory_refs(item))
    return list(dict.fromkeys(refs))


def hex_bytes(value: bytes | str) -> str:
    if isinstance(value, bytes):
        return "0x" + value.hex()
    if hasattr(value, "hex") and not isinstance(value, str):
        return "0x" + bytes(value).hex()
    text = str(value)
    return text if text.startswith("0x") else "0x" + text


def h160_signatory(ref: str) -> Optional[str]:
    """Return the H160 behind an explicit address or an address-book contact."""
    from ..evm.addresses import is_h160

    if is_receiving_address(ref) or is_bittensor_address(ref):
        return None
    candidate = ref if is_h160(ref.lower()) else cfg.get_address(ref)
    if candidate and is_h160(candidate.lower()):
        return candidate.lower()
    return None


def require_native_signatory(ref: str) -> None:
    if h160_signatory(ref) is not None:
        raise ValueError(
            f"Cannot derive a multisig offline from H160 signatory {ref!r}. "
            "Use the owner's SS58 address or pin it online with btcli multisig add."
        )


async def pin_h160_signatories(client, refs: list[str]) -> list[str]:
    """Replace H160 members with immutable AccountIds from one finalized block."""
    from ..evm.addresses import h160_to_ss58, ss58_to_h160_truncated
    from ..seed_migration import normalize_account_value

    pinned = list(refs)
    block = None
    for index, ref in enumerate(refs):
        h160 = h160_signatory(ref)
        if h160 is None:
            continue
        if block is None:
            block = await client.finalized_block()
            if block is None:
                raise ValueError("Cannot pin an H160 signatory without a finalized block")
        owner = await client.query(("HashedAccounts", "EvmAliases"), [h160], block=block)
        if owner is None:
            pinned[index] = h160_to_ss58(h160)
        else:
            address = normalize_account_value(owner)
            if address is None or ss58_to_h160_truncated(address) != h160:
                raise ValueError(f"Invalid native AccountId for H160 signatory {ref!r}")
            pinned[index] = address
    return pinned


def _soft_resolve_coldkey(app_ctx, ref: str) -> Optional[str]:
    """Resolve a coldkey ref without exiting the CLI."""
    if h160_signatory(ref) is not None:
        return None
    if is_receiving_address(ref):
        try:
            return app_ctx.identity_address(ref)
        except ValueError:
            return None
    if is_bittensor_address(ref):
        return ref
    booked = cfg.get_address(ref)
    if booked:
        try:
            return app_ctx.identity_address(booked)
        except ValueError:
            return None
    try:
        wallet = wallets.open_wallet(name=ref, path=app_ctx.wallet_path)
        return public_key_from_file(wallet.coldkeypub_file.path).ss58_address
    except Exception:
        return None


def _address_book_name(ss58: str) -> Optional[str]:
    for entry in cfg.load_addresses():
        if str(entry.get("address")) == ss58:
            name = entry.get("name")
            return str(name) if name else None
    return None


def _is_pq_local_wallet(app_ctx, wallet_name: str) -> bool:
    try:
        from ..pq_migration import is_pq_wallet

        wallet = wallets.open_wallet(name=wallet_name, path=app_ctx.wallet_path)
        return is_pq_wallet(wallet, "coldkey")
    except Exception:
        return False


def _local_wallet_priority(app_ctx, wallet_name: str) -> tuple[int, int, int, str]:
    """Rank same-SS58 local wallets: PQ+secret > classical+secret > PQ-pub > classical-pub."""
    has_secret = _has_coldkey_secret(app_ctx, wallet_name)
    is_pq = _is_pq_local_wallet(app_ctx, wallet_name)
    return (
        0 if (is_pq and has_secret) else 1,
        0 if has_secret else 1,
        0 if is_pq else 1,
        wallet_name,
    )


def _preferred_local_by_ss58(app_ctx, locals_: list[tuple[str, str]]) -> dict[str, str]:
    """Pick the best local wallet for each distinct member SS58."""
    grouped: dict[str, list[str]] = {}
    for name, ss58 in locals_:
        grouped.setdefault(ss58, []).append(name)
    return {
        ss58: min(names, key=lambda n: _local_wallet_priority(app_ctx, n))
        for ss58, names in grouped.items()
    }


def _wallet_name_for_ss58(app_ctx, ss58: str) -> Optional[str]:
    try:
        matches = [
            coldkey.name
            for coldkey in wallets.list_wallets_detailed(app_ctx.wallet_path)
            if coldkey.ss58 == ss58
        ]
        if matches:
            return min(matches, key=lambda n: _local_wallet_priority(app_ctx, n))
        return None
    except Exception:
        return None


def _portable_signatory_ref(ref: str) -> bool:
    """True when ``ref`` is an explicit alias/wallet name, not a bare ss58 address."""
    return not is_bittensor_address(ref)


def resolve_signatory_name(
    app_ctx,
    ss58: str,
    *,
    preset_ref: Optional[str] = None,
) -> str:
    """Best short name for an ss58: preset alias, local wallet, address book, then ss58."""
    if preset_ref and _portable_signatory_ref(preset_ref):
        return preset_ref
    wallet = _wallet_name_for_ss58(app_ctx, ss58)
    if wallet:
        return wallet
    booked = _address_book_name(ss58)
    if booked:
        return booked
    return ss58


def format_signatory_display(ss58: str, name: Optional[str] = None) -> str:
    """Human-readable signer label, e.g. ``vune (5Fev...)``."""
    label = name or ss58
    if label != ss58:
        return f"{label} ({ss58})"
    return ss58


def format_multisig_display(address: Optional[str], preset: Optional[str] = None) -> Optional[str]:
    """Human-readable multisig label, e.g. ``finney-trium (5DcS...)``."""
    if preset and address:
        return f"{preset} ({address})"
    return address or preset


def signatory_labels(
    app_ctx,
    refs: list[str],
    *,
    signatories: Optional[list[str]] = None,
) -> dict[str, str]:
    """Map ss58 addresses to the best local short name for each signatory."""
    preset_by_addr: dict[str, str] = {}
    for ref in refs:
        address = _soft_resolve_coldkey(app_ctx, ref)
        if address:
            preset_by_addr[address] = ref
    targets = signatories if signatories is not None else list(preset_by_addr.keys())
    return {
        ss58: resolve_signatory_name(app_ctx, ss58, preset_ref=preset_by_addr.get(ss58))
        for ss58 in targets
    }


def _replay_wallet_label(addr_to_ref: dict[str, str], ss58: str) -> str:
    ref = addr_to_ref.get(ss58, ss58)
    return ref if _portable_signatory_ref(ref) else ss58


def _replay_other_signatory_refs(
    signatories: list[str],
    addr_to_ref: dict[str, str],
    co_signer_ss58: str,
) -> Optional[list[str]]:
    """Other signers for ``--other-signatories`` when we know explicit non-ss58 refs."""
    others = [addr_to_ref[addr] for addr in signatories if addr != co_signer_ss58]
    if not others:
        return None
    if not all(_portable_signatory_ref(ref) for ref in others):
        return None
    return others


def build_replay_command(
    app_ctx,
    *,
    target: str,
    params: dict,
    args_file: Optional[str],
    sudo: bool,
    threshold: int,
    signatories: list[str],
    wallet_label: str,
    signer_role: str = "coldkey",
    preset: Optional[str] = None,
    other_signatory_labels: Optional[list[str]] = None,
    proxy_for: Optional[str] = None,
    force_proxy_type: Optional[str] = None,
    signer_backend: Optional[str] = None,
    account_mode: str = "legacy",
) -> str:
    """Build a copy-paste ``btcli call`` command for a co-signer."""
    parts = ["btcli"]
    if signer_backend in _EXTERNAL_BACKENDS:
        # Global option, before the subcommand: `btcli call` has its own
        # --signer for coldkey/hotkey.
        parts.append(f"--signer {signer_backend}")
    if app_ctx.network != "finney":
        parts.append(f"-n {shlex.quote(app_ctx.network)}")
    parts.append(f"call {target}")
    if args_file:
        parts.append(f"--args-file {shlex.quote(args_file)}")
    elif params:
        parts.append(f"--args {shlex.quote(json.dumps(params, separators=(',', ':')))}")
    if sudo:
        parts.append("--sudo")
    if proxy_for:
        # The raw ss58, not a book name: co-signers approve by call hash, so
        # their command must rebuild the byte-identical Proxy.proxy wrapper
        # even without this machine's proxy book.
        parts.append(f"--proxy-for {shlex.quote(proxy_for)}")
        if force_proxy_type:
            parts.append(f"--force-proxy-type {shlex.quote(force_proxy_type)}")
    if preset:
        # ``-w <multisig>`` wraps the call; ``--signatory`` pins the member
        # (name or ss58) so the right key signs even when several member
        # wallets exist on the co-signer's machine.
        parts.append(f"-w {shlex.quote(preset)}")
        parts.append(f"--signatory {shlex.quote(wallet_label)}")
    elif other_signatory_labels:
        parts.append(f"--multisig-threshold {threshold}")
        parts.append(f"--other-signatories {shlex.quote(','.join(other_signatory_labels))}")
        parts.append(f"-w {shlex.quote(wallet_label)}")
    else:
        parts.append(f"--multisig-threshold {threshold}")
        parts.append(f"--signatories {shlex.quote(','.join(signatories))}")
        parts.append(f"-w {shlex.quote(wallet_label)}")
    if validate_account_mode(account_mode) == "safe":
        parts.append("--multisig-account-mode safe")
    if signer_role != "coldkey":
        parts.append(f"--signer {signer_role}")
    return " ".join(parts)


def saved_account_mode(name: Optional[str]) -> str:
    entry = cfg.get_multisig(name) if name else None
    return validate_account_mode((entry or {}).get("account_mode", "legacy"))


def resolve_native_signatories(app_ctx, refs: list[str]) -> list[str]:
    """Resolve native SS58 addresses, wallet names and native address-book contacts."""
    resolved: list[str] = []
    for ref in refs:
        require_native_signatory(ref)
        address = app_ctx.resolve_account("coldkey_ss58", ref)
        if not address:
            raise ValueError(f"cannot resolve signatory {ref!r}")
        resolved.append(address)
    return list(dict.fromkeys(resolved))


def resolve_multisig(
    app_ctx,
    *,
    multisig_name: Optional[str] = None,
    threshold: Optional[int] = None,
    signatories: Optional[str] = None,
    other_signatories: Optional[str] = None,
    signer: str = "coldkey",
    wallet_default: Optional[str] = None,
    account_mode: Optional[str] = None,
) -> tuple[Optional[int], list[str], Optional[str], list[str]]:
    """Resolve multisig settings from a preset name, inline flags, or -w wallet name."""
    inline = threshold is not None or signatories or other_signatories
    if not multisig_name and not inline and wallet_default and cfg.get_multisig(wallet_default):
        multisig_name = wallet_default
    if multisig_name and inline:
        raise ValueError("use either --multisig NAME or inline multisig flags, not both")
    if multisig_name:
        entry = cfg.get_multisig(multisig_name)
        if entry is None:
            raise ValueError(
                f"unknown multisig {multisig_name!r}; run `btcli multisig add NAME` "
                "or `btcli multisig list`"
            )
        saved_mode = validate_account_mode(entry.get("account_mode", "legacy"))
        if account_mode is not None and validate_account_mode(account_mode) != saved_mode:
            raise ValueError("account mode does not match the saved multisig")
        app_ctx.multisig_account_mode = saved_mode
        refs = list(entry["signatories"])
        return (
            int(entry["threshold"]),
            resolve_native_signatories(app_ctx, refs),
            multisig_name,
            refs,
        )
    app_ctx.multisig_account_mode = validate_account_mode(account_mode or "legacy")
    if threshold is None:
        return None, [], None, []
    if threshold < 1:
        raise ValueError("threshold must be >= 1")
    if signatories and other_signatories:
        raise ValueError("pass either --signatories or --other-signatories, not both")
    if signatories:
        refs = split_signatory_refs(signatories)
        sigs = app_ctx.resolve_signatory_list(signatories)
    elif other_signatories:
        refs = split_signatory_refs(other_signatories)
        sigs = app_ctx.resolve_signatory_list(other_signatories)
        wallet = app_ctx.wallet()
        self_addr = (
            wallet.coldkeypub.ss58_address if signer == "coldkey" else wallet.hotkey.ss58_address
        )
        sigs = list(dict.fromkeys([*sigs, self_addr]))
        refs = [*refs, app_ctx.wallet_name]
    else:
        raise ValueError("with --multisig-threshold, pass --signatories or --other-signatories")
    return threshold, sigs, None, refs


def derive_saved_multisig_address(app_ctx, name: str) -> Optional[str]:
    """Derived ss58 of the saved multisig ``name``, or None when not in the book.

    Signatory identities resolve locally from their public descriptors.
    Derivation is independent of the selected chain and requires no connection.
    """
    entry = cfg.get_multisig(name)
    if entry is None:
        return None
    signatories = resolve_native_signatories(app_ctx, list(entry["signatories"]))
    return multisig_account(
        signatories, int(entry["threshold"]), account_mode=entry.get("account_mode", "legacy")
    ).ss58_address


def saved_multisig_accounts(app_ctx) -> list[tuple[str, str]]:
    """``(name, derived ss58)`` for every saved multisig resolvable locally.

    Same offline derivation as ``derive_saved_multisig_address``, but soft:
    invalid presets or those whose signatories cannot all be resolved here are
    skipped instead of aborting, so bulk read-only views (``wallet balance
    --all``) degrade gracefully.
    """
    accounts: list[tuple[str, str]] = []
    for entry in cfg.load_multisigs():
        name = entry.get("name")
        threshold = int(entry.get("threshold") or 0)
        refs = list(entry.get("signatories") or [])
        if not name or threshold < 1 or not refs:
            continue
        signatories = [_soft_resolve_coldkey(app_ctx, ref) for ref in refs]
        if any(address is None for address in signatories):
            continue
        unique = list(dict.fromkeys(signatories))
        try:
            address = multisig_account(
                unique, threshold, account_mode=entry.get("account_mode", "legacy")
            ).ss58_address
        except ValueError:
            continue
        accounts.append((str(name), address))
    return accounts


def resolve_multisig_preset(app_ctx, name: str) -> tuple[int, list[str], list[str]]:
    """Return threshold, resolved ss58 signatories, and preset refs."""
    threshold, signatories, _, refs = resolve_multisig(app_ctx, multisig_name=name)
    if threshold is None:
        raise ValueError(f"unknown multisig {name!r}")
    return threshold, signatories, refs


_MULTISIG_OPS = frozenset(
    {
        "multisig_approve",
        "multisig_cancel",
        "multisig_execute",
        "multisig_threshold_1",
    }
)

# Delayed-proxy *execution* (`proxy_announced`) only needs one funded signer
# to pay fees — the on-chain delegate is already recorded on the announcement
# (often a multisig address). Cancellation (`remove_announcement`) is signed
# as the announcement owner, so a multisig controller must Multisig-wrap it
# (threshold approvals); do not put it in this set.
_PROXY_ANNOUNCEMENT_FEE_PAYER_OPS = frozenset(
    {
        "execute_proxy_announced",
    }
)


def _address_book_signer(ref: str) -> Optional[str]:
    """The stored signing backend for an address-book name or ss58, if tagged."""
    entry = cfg.get_address_entry(ref)
    if not entry:
        return None
    backend = str(entry.get("signer") or "").strip().lower()
    return backend if backend in _EXTERNAL_BACKENDS else None


def resolve_member_ref(app_ctx, ref: str, signatories: list[str]) -> Optional[tuple[str, str]]:
    """Resolve a ``--signatory`` value to ``(name, ss58)`` when it names a member."""
    require_native_signatory(ref)
    if is_receiving_address(ref) or is_bittensor_address(ref):
        account = parse_recipient(ref).account
        if account in signatories:
            return resolve_signatory_name(app_ctx, account), account
        return None
    for wallet_name, ss58 in local_signatory_wallets(app_ctx, signatories):
        if wallet_name == ref:
            return wallet_name, ss58
    booked = cfg.get_address(ref)
    if booked:
        account = parse_recipient(booked).account
        if account in signatories:
            return ref, account
    return None


def prompt_member_backend(app_ctx, *, ref: str, ss58: str) -> Optional[str]:
    """Ask how a walletless, untagged multisig member signs.

    Interactive sessions get a selection (vault, ledger, or extension); the
    answer is persisted as the contact's ``signer`` tag so future runs don't
    ask. Returns ``None`` in non-interactive sessions — callers keep their
    error path there.
    """
    # Inline import: prompt.py imports AppContext, whose module imports this
    # one — a top-level import would be circular.
    from .prompt import PromptSpec, fill_missing, interactive

    if not interactive(app_ctx):
        return None

    def _parse(_app_ctx, raw: str) -> str:
        value = raw.strip().lower()
        if value not in _EXTERNAL_BACKENDS:
            options = ", ".join(sorted(_EXTERNAL_BACKENDS))
            raise ValueError(f"choose one of: {options}")
        return value

    answers: dict = {}
    fill_missing(
        app_ctx,
        [
            PromptSpec(
                field="member_backend",
                flag="--signer",
                help=f"How does member {ref} sign? It has no local wallet or saved tag.",
                parse=_parse,
                placeholder="vault/ledger/extension",
                default="vault",
            )
        ],
        answers,
    )
    backend = answers["member_backend"]
    entry = cfg.get_address_entry(ref) or cfg.get_address_entry(ss58)
    if entry and entry.get("name"):
        cfg.add_address({**entry, "signer": backend})
        app_ctx.output.message(
            f"[dim]saved signer tag on contact {entry['name']} — future runs won't ask "
            f"(change with `btcli addr add {entry['name']} --signer …`)[/dim]"
        )
    return backend


def plan_signatory_rounds(
    app_ctx,
    refs: list[str],
    *,
    signatories: list[str],
    threshold: int,
    preset: str,
) -> list[tuple[str, str, str]]:
    """Validate repeated ``--signatory`` values into ordered signing rounds.

    Each ref is a member (local wallet, address-book name, or ss58) with an
    optional ``=backend`` suffix. Returns ``(name, ss58, backend)`` per round,
    where ``backend`` is ``wallet`` or one of the external backends. The
    backend is inferred when not forced: a local member wallet signs with its
    file, otherwise the address-book ``signer`` tag decides.
    """
    if len(refs) > threshold:
        raise ValueError(
            f"multisig {preset!r} executes after {threshold} approvals, but "
            f"{len(refs)} --signatory members were given; pass at most {threshold}"
        )
    locals_ = local_signatory_wallets(app_ctx, signatories)
    locals_by_ss58 = _preferred_local_by_ss58(app_ctx, locals_)
    local_ss58_by_name = {wallet_name: wallet_ss58 for wallet_name, wallet_ss58 in locals_}
    rounds: list[tuple[str, str, str]] = []
    seen: set[str] = set()
    for raw in refs:
        ref, _, forced = raw.partition("=")
        forced = forced.strip().lower() or None
        if forced is not None and forced != "wallet" and forced not in _EXTERNAL_BACKENDS:
            raise ValueError(
                f"unknown backend {forced!r} in --signatory {raw!r}; "
                "use wallet, vault, ledger, or extension"
            )
        member = resolve_member_ref(app_ctx, ref, signatories)
        if member is None:
            raise ValueError(f"--signatory {ref!r} is not a member of multisig {preset!r}")
        name, ss58 = member
        if ss58 in seen:
            raise ValueError(
                f"--signatory {ref!r} repeats member {name}; each member approves once"
            )
        seen.add(ss58)
        backend = forced
        if backend is None:
            if ss58 in locals_by_ss58:
                backend = "wallet"
            else:
                backend = _address_book_signer(ref) or _address_book_signer(ss58)
        if backend is None:
            backend = prompt_member_backend(app_ctx, ref=ref, ss58=ss58)
        if backend is None:
            raise ValueError(
                f"member {ref!r} has no local wallet and no saved signing backend; "
                f"pass `--signatory {ref}=vault` (or ledger/extension), or tag the "
                f"contact once: `btcli addr add {ref} --signer vault`"
            )
        if backend == "wallet":
            if ss58 not in locals_by_ss58:
                raise ValueError(f"member {ref!r} has no local wallet for --signatory {ref}=wallet")
            name = ref if local_ss58_by_name.get(ref) == ss58 else locals_by_ss58[ss58]
        rounds.append((name, ss58, backend))
    return rounds


def _has_coldkey_secret(app_ctx, wallet_name: str) -> bool:
    """Whether the local wallet dir holds a coldkey secret (not pubkey-only).

    Vault companion wallets carry only ``coldkeypub.txt``; they are local for
    address resolution but cannot sign with a file.
    """
    root = Path(app_ctx.wallet_path or wallets.DEFAULT_WALLET_PATH).expanduser()
    return (root / wallet_name / "coldkey").is_file()


def plan_default_rounds(
    app_ctx, *, signatories: list[str], threshold: int
) -> Optional[list[tuple[str, str, str]]]:
    """Rounds derived from this device when ``-w <multisig>`` has no ``--signatory``.

    Every member the device can sign for becomes a round: a local wallet
    holding a coldkey secret signs with its file, otherwise a saved
    address-book ``signer`` tag (vault/ledger/extension) decides. Members with
    neither are skipped — they presumably sign elsewhere. Local wallets go
    first (passwords before QR scans), then the preset's order; the list is
    cut at ``threshold``, past which approvals would be redundant.

    Returns ``None`` when fewer than two members are signable here, or for a
    1-of-N preset — those stay on the ordinary single-approval flow (including
    its member picker and error messages).
    """
    if threshold < 2:
        return None
    locals_by_ss58 = _preferred_local_by_ss58(
        app_ctx, local_signatory_wallets(app_ctx, signatories)
    )
    rounds: list[tuple[str, str, str]] = []
    for ss58 in signatories:
        name = locals_by_ss58.get(ss58)
        if name is not None and _has_coldkey_secret(app_ctx, name):
            rounds.append((name, ss58, "wallet"))
            continue
        backend = _address_book_signer(ss58) or (_address_book_signer(name) if name else None)
        if backend:
            entry = cfg.get_address_entry(ss58) or (cfg.get_address_entry(name) if name else None)
            display = (entry or {}).get("name") or name or ss58
            rounds.append((display, ss58, backend))
    if len(rounds) < 2:
        return None
    rounds.sort(key=lambda r: r[2] != "wallet")  # stable: locals first, book order kept
    return rounds[:threshold]


def infer_external_signer_from_signatory(app_ctx, signatories: list[str]) -> None:
    """If ``--signatory`` names a tagged Vault/Ledger/extension contact, use it.

    ``--signatory VAULT`` is enough when the address-book entry was saved with
    ``--vault`` / ``--signer vault``; an untagged walletless member is asked
    interactively (and the answer saved as the tag). Does nothing when a
    backend is already chosen, or when the name is a local member wallet.
    """
    if (getattr(app_ctx, "signer_backend", None) or "").strip():
        return
    chosen = getattr(app_ctx, "signatory_wallet", None)
    if not chosen:
        return
    for name, ss58 in local_signatory_wallets(app_ctx, signatories):
        if chosen in (name, ss58):
            return
    member = resolve_member_ref(app_ctx, chosen, signatories)
    if member is None:
        return
    _name, ss58 = member
    backend = _address_book_signer(chosen) or _address_book_signer(ss58)
    if backend is None and any(
        address == ss58 for _, address in local_signatory_wallets(app_ctx, signatories)
    ):
        return
    if backend is None:
        backend = prompt_member_backend(app_ctx, ref=chosen, ss58=ss58)
    if backend is None:
        return
    app_ctx.signer_backend = backend
    if not getattr(app_ctx, "signer_address", None):
        app_ctx.signer_address = chosen if backend == "vault" else ss58


def external_signer_member(
    app_ctx, *, preset: str, signatories: list[str]
) -> Optional[tuple[str, str]]:
    """The multisig member an external backend (vault/ledger/extension) signs for.

    Returns ``(name, ss58)`` when ``--signer-address``, ``--signatory``, or
    the config/wallet fallbacks resolve to one of ``signatories`` — that
    member signs, and no local wallet files are needed. Returns None when no
    external backend is active or no address is configured (callers fall back
    to picking a local member wallet). Errors when the external address is
    not a member, since signing would produce an approval the multisig ignores.
    """
    address = app_ctx.external_signer_address()
    if not address:
        return None
    if address not in signatories:
        raise ValueError(
            f"external signer account {address} is not a member of multisig {preset!r}; "
            "pass --signatory with one of its members"
        )
    name = resolve_signatory_name(app_ctx, address)
    return name, address


def local_signatory_wallets(app_ctx, signatories: list[str]) -> list[tuple[str, str]]:
    """Local coldkey wallets whose ss58 is in ``signatories``: ``(name, ss58)``."""
    wanted = set(signatories)
    found: list[tuple[str, str]] = []
    try:
        for coldkey in wallets.list_wallets_detailed(app_ctx.wallet_path):
            if coldkey.ss58 in wanted:
                found.append((coldkey.name, coldkey.ss58))
    except Exception:
        return []
    # Stable order matching the resolved signatory list.
    order = {ss58: index for index, ss58 in enumerate(signatories)}
    found.sort(key=lambda item: order.get(item[1], len(order)))
    return found


def pick_local_signatory(app_ctx, *, preset: str, signatories: list[str]) -> tuple[str, str]:
    """Choose which local member coldkey signs for a saved multisig.

    Returns ``(wallet_name, ss58)``. ``--signatory`` names the member (local
    wallet, address-book name, or ss58); otherwise auto-selects when exactly
    one member is present locally, prompts when several are, and errors when
    none are. Address-book members without a local wallet need ``--signer vault``
    (or a ``signer: vault`` tag on the contact).
    """
    from .prompt import PromptSpec, fill_missing, interactive

    locals_ = local_signatory_wallets(app_ctx, signatories)
    preferred_by_ss58 = _preferred_local_by_ss58(app_ctx, locals_)
    chosen = getattr(app_ctx, "signatory_wallet", None)
    if chosen:
        # 1. Exact local wallet name match takes precedence (e.g. choosing between
        #    a classical wallet and a migrated PQ wallet sharing the same SS58).
        for name, ss58 in locals_:
            if chosen == name:
                return name, ss58
        # 2. Match by SS58 or address-book alias using
        #    the preferred local wallet (PQ+secret > classical+secret > pubkey-only).
        member = resolve_member_ref(app_ctx, chosen, signatories)
        target_ss58 = member[1] if member is not None else chosen
        if target_ss58 in preferred_by_ss58:
            return preferred_by_ss58[target_ss58], target_ss58
        known = ", ".join(name for name, _ in locals_) or "none found under --wallet-path"
        if member is not None:
            raise ValueError(
                f"--signatory {chosen!r} is a member of {preset!r} but has no "
                "local wallet; pass `--signer vault` (or ledger/extension) to "
                "sign as this member"
            )
        raise ValueError(
            f"--signatory {chosen!r} is not a local member wallet of multisig {preset!r}; "
            f"local members: {known}"
        )
    unique_locals = [
        (preferred_by_ss58[ss58], ss58) for ss58 in signatories if ss58 in preferred_by_ss58
    ]
    if not unique_locals:
        raise ValueError(
            f"no local signatory wallet for multisig {preset!r}; "
            "install one of its member coldkeys under --wallet-path, pass "
            f"`--multisig {preset} -w <signatory>`, or sign externally with "
            "`--signer vault` (also: extension, ledger); `--signatory` already names the member"
        )
    if len(unique_locals) == 1:
        # The review card names the signer too; this early line exists so a
        # coldkey password prompt that follows is attributable to a wallet.
        name, ss58 = unique_locals[0]
        app_ctx.output.message(f"[dim]signing as local member {name or ss58} of {preset}[/dim]")
        return name, ss58

    by_name = {name: ss58 for name, ss58 in unique_locals}
    if app_ctx.assume_yes or not interactive(app_ctx):
        raise ValueError(
            f"multisig {preset!r} has {len(unique_locals)} local member wallets "
            f"({', '.join(by_name)}); pass `--signatory <member>` to choose one "
            "non-interactively"
        )

    def _parse(app_ctx_, raw: str) -> str:
        if raw not in by_name:
            known = ", ".join(sorted(by_name))
            raise ValueError(f"unknown local signatory {raw!r}; choose one of: {known}")
        return raw

    answers: dict = {}
    fill_missing(
        app_ctx,
        [
            PromptSpec(
                field="signatory_wallet",
                flag="--signatory",
                help=f"Which local member of multisig {preset!r} signs this approval.",
                parse=_parse,
                default=unique_locals[0][0],
            )
        ],
        answers,
    )
    name = answers["signatory_wallet"]
    return name, by_name[name]


async def pending_timepoint_for_call(
    client,
    *,
    signatories: list[str],
    threshold: int,
    call_hash: str,
    signer_ss58: str,
    account_mode: str = "legacy",
) -> Optional[dict[str, int]]:
    """Return the opening timepoint for a pending op matching ``call_hash``.

    Errors if this signer already approved. Returns ``None`` when nothing is
    pending (caller should open a new operation).
    """
    ms = await client.multisig(signatories, threshold, account_mode=account_mode)
    wanted = hex_bytes(call_hash)
    for row in await list_pending_multisig_ops(client, ms.address):
        if row["call_hash"] != wanted:
            continue
        if signer_ss58 in row.get("approvals") or []:
            raise ValueError(
                f"this signatory already approved pending call {wanted}; "
                "wait for another member, or cancel the operation"
            )
        return dict(row["timepoint"])
    return None


def wrap_intent_for_multisig_wallet(app_ctx, intent):
    """If ``-w`` names a saved multisig, rewrite ``intent`` as a multisig approval.

    Picks a member to sign (a local coldkey, or a Vault/Ledger/extension
    contact named by ``--signatory``), converts the original intent into a
    ``multisig_execute`` / ``multisig_threshold_1`` wrapper (same shape as
    ``btcli call --multisig``), and auto-fills the opening ``timepoint`` when a
    matching pending operation already exists — so every co-signer can re-run
    the same ``btcli wallet transfer -w <multisig> ...`` command.

    Raises ``ValueError`` when the preset or local signatory set is unusable.
    """
    from ..intents.multisig import (
        MultisigExecute,
        MultisigIntentAdapter,
        MultisigThreshold1,
        MultisigThreshold1IntentAdapter,
    )

    if getattr(intent, "op", None) in _MULTISIG_OPS:
        return intent
    preset = app_ctx.wallet_name
    if not preset or cfg.get_multisig(preset) is None:
        return intent

    if getattr(intent, "op", None) in _PROXY_ANNOUNCEMENT_FEE_PAYER_OPS:
        # -w names the protected controller (possibly a multisig). Use a local
        # member only as the extrinsic fee payer; do not Multisig-wrap.
        _threshold, signatories, _refs = resolve_multisig_preset(app_ctx, preset)
        if not (app_ctx.signatory_wallet or app_ctx.signer_backend or app_ctx.signer_address):
            # The ordinary multisig flow would collect several available
            # approvals. Execution is permissionless: select its first usable
            # fee payer and submit exactly once instead.
            rounds = plan_default_rounds(app_ctx, signatories=signatories, threshold=_threshold)
            if rounds:
                name, ss58, backend = rounds[0]
                app_ctx.signatory_wallet = name if backend == "wallet" else ss58
                app_ctx.signer_backend = None if backend == "wallet" else backend
                app_ctx.signer_address = (
                    None if backend == "wallet" else name if backend == "vault" else ss58
                )
        infer_external_signer_from_signatory(app_ctx, signatories)
        external = external_signer_member(app_ctx, preset=preset, signatories=signatories)
        if external:
            member_name, _signer_ss58 = external
        else:
            member_name, _signer_ss58 = pick_local_signatory(
                app_ctx, preset=preset, signatories=signatories
            )
            app_ctx.wallet_name = member_name
        app_ctx.wallet_given = True
        app_ctx.output.message(
            f"[dim]paying announcement fees as member {member_name} "
            "(no multisig wrap — proxy_announced only needs one fee payer)[/dim]"
        )
        return intent

    threshold, signatories, _refs = resolve_multisig_preset(app_ctx, preset)
    # Chained rounds after the first repeat this wrap with another member; the
    # driver already announced the sequence, so the per-wrap narration would
    # only repeat itself.
    first_wrap = getattr(app_ctx, "_rounds_index", None) in (None, 0)
    if first_wrap and getattr(intent, "signer", None) == "hotkey":
        # Hotkey-signed ops work too: the inner call dispatches with the
        # multisig account as its origin, and the chain accepts it only if
        # that account is the registered hotkey. Members still approve with
        # their own (cold) keys — no hotkey file signs anything.
        ms_addr = app_ctx._saved_multisig_address(preset)
        app_ctx.output.message(
            f"[dim]note: {intent.op} runs with the multisig account as its hotkey "
            f"— {preset} ({ms_addr}) must be the registered hotkey on-chain[/dim]"
        )
    infer_external_signer_from_signatory(app_ctx, signatories)
    external = external_signer_member(app_ctx, preset=preset, signatories=signatories)
    if external:
        # An external backend (vault/ledger/extension) holds the member key;
        # no local wallet files are involved, so wallet_name stays untouched.
        member_name, signer_ss58 = external
    else:
        member_name, signer_ss58 = pick_local_signatory(
            app_ctx, preset=preset, signatories=signatories
        )
        # The signing wallet is the local member that actually unlocks a coldkey.
        app_ctx.wallet_name = member_name
    # Remember the multisig account name for summaries.
    app_ctx.multisig_wallet_name = preset
    app_ctx.wallet_given = True

    others = [ss58 for ss58 in signatories if ss58 != signer_ss58]
    call_dict = intent.to_dict()

    # No narration here: the pre-sign review card carries a "Multisig" stage
    # (account, threshold, signer), so a log line would only repeat it.
    if threshold == 1:
        dispatch = MultisigThreshold1(
            other_signatories=others, call=call_dict, account_mode=saved_account_mode(preset)
        )
        return MultisigThreshold1IntentAdapter(dispatch=dispatch, semantic=intent)

    dispatch = MultisigExecute(
        threshold=threshold,
        other_signatories=others,
        call=call_dict,
        timepoint=None,
        account_mode=saved_account_mode(preset),
    )
    return MultisigIntentAdapter(
        dispatch=dispatch,
        semantic=intent,
        # In a chained run, rounds after the first approve round 1's exact
        # call bytes (see AppContext._rounds_call_data).
        inner_call_data=getattr(app_ctx, "_rounds_call_data", None),
    )


def multisig_list_records(
    app_ctx,
    entries: Optional[list[dict[str, Any]]] = None,
) -> list[dict[str, Any]]:
    """Build saved multisig rows locally, deriving only complete signer sets."""
    rows: list[dict[str, Any]] = []
    for entry in entries if entries is not None else cfg.load_multisigs():
        name = entry.get("name")
        if not name:
            continue
        threshold = int(entry.get("threshold") or 0)
        refs = list(entry.get("signatories") or [])
        signatory_rows = [
            {"name": ref, "ss58": _soft_resolve_coldkey(app_ctx, ref)} for ref in refs
        ]
        signatories = list(dict.fromkeys(row["ss58"] for row in signatory_rows))
        multisig_address = None
        if signatories and None not in signatories and 1 <= threshold <= len(signatories):
            with contextlib.suppress(ValueError):
                multisig_address = multisig_account(
                    signatories, threshold, account_mode=entry.get("account_mode", "legacy")
                ).ss58_address
        rows.append(
            {
                "name": name,
                "kind": "multisig",
                "threshold": threshold,
                "account_mode": entry.get("account_mode", "legacy"),
                "signatory_count": len(refs),
                "ss58": multisig_address,
                "signatories": signatory_rows,
                "note": entry.get("note", ""),
            }
        )
    rows.sort(key=lambda row: str(row["name"]).lower())
    return rows


def _json_friendly(value: Any) -> Any:
    if hasattr(value, "value"):
        value = value.value
    if isinstance(value, bytes):
        return "0x" + value.hex()
    if isinstance(value, dict):
        return {str(k): _json_friendly(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_json_friendly(v) for v in value]
    return value


def _multiaddress_ss58(value: Any) -> Optional[str]:
    """The ss58 inside a decoded MultiAddress (a plain string or {"Id": ss58})."""
    if isinstance(value, str):
        return value
    if isinstance(value, dict) and len(value) == 1:
        inner = next(iter(value.values()))
        if isinstance(inner, str):
            return inner
    return None


def _proxy_type_name(value: Any) -> Optional[str]:
    """The variant name of a decoded Option<ProxyType> (string or {name: None})."""
    if isinstance(value, str):
        return value
    if isinstance(value, dict) and len(value) == 1:
        return str(next(iter(value.keys())))
    return None


def _call_spec_from_decoded(raw_call: Any) -> Optional[dict[str, Any]]:
    value = raw_call.value if hasattr(raw_call, "value") else raw_call
    if not isinstance(value, dict):
        return None
    module = value.get("call_module")
    function = value.get("call_function")
    args = {
        str(arg.get("name")): _json_friendly(arg.get("value"))
        for arg in (value.get("call_args") or [])
        if arg.get("name") is not None
    }
    if module == "Proxy" and function == "proxy":
        # Proxied dispatch: recurse into the inner call (which may itself be
        # Sudo.sudo) and record the real account so co-signer commands can
        # rebuild the identical wrapper.
        inner = args.pop("call", None)
        real = _multiaddress_ss58(args.get("real"))
        if inner is None or real is None:
            return None
        inner_spec = _call_spec_from_decoded(inner)
        if inner_spec is None:
            return None
        inner_spec["proxy_for"] = real
        forced = _proxy_type_name(args.get("force_proxy_type"))
        if forced is not None:
            inner_spec["force_proxy_type"] = forced
        return inner_spec
    if module == "Sudo" and function == "sudo":
        inner = args.pop("call", None)
        if inner is None:
            return None
        inner_spec = _call_spec_from_decoded(inner)
        if inner_spec is None:
            return None
        inner_spec["sudo"] = True
        return inner_spec
    if not module or not function:
        return None
    return {
        "target": f"{module}.{function}",
        "params": args,
        "sudo": False,
    }


async def decode_call_data(client, call_data: str) -> Optional[dict[str, Any]]:
    """Decode scale-encoded call bytes into target, params, and sudo flag."""
    try:
        raw = await client.decode_scale("Call", call_data)
    except Exception:
        return None
    spec = _call_spec_from_decoded(raw)
    if spec is None:
        return None
    spec["call_data"] = hex_bytes(call_data)
    return spec


async def resolve_call_spec(
    client,
    *,
    call_hash: str,
    call_data: Optional[str] = None,
    timepoint: Optional[dict[str, int]] = None,
    multisig_address: Optional[str] = None,
    account_mode: str = "legacy",
) -> Optional[dict[str, Any]]:
    """Resolve call target/params from cache, call_data hex, or opening extrinsic."""
    cached = cfg.get_multisig_cache(hex_bytes(call_hash))
    if cached and (
        multisig_address is None
        or (
            cached.get("multisig_address") == multisig_address
            and cached.get("account_mode", "legacy") == account_mode
        )
    ):
        return cached
    if call_data:
        data_hex = hex_bytes(call_data)
        computed = "0x" + blake2b(bytes.fromhex(data_hex[2:]), digest_size=32).hexdigest()
        if computed.lower() != hex_bytes(call_hash).lower():
            raise ValueError(
                f"--call-data does not match call hash {hex_bytes(call_hash)} "
                f"(blake2_256 of the data is {computed})"
            )
        spec = await decode_call_data(client, call_data)
        if spec:
            spec["call_hash"] = hex_bytes(call_hash)
        return spec
    if timepoint:
        spec = await fetch_call_from_timepoint(
            client,
            height=int(timepoint["height"]),
            index=int(timepoint["index"]),
        )
        if spec is None or spec.get("account_mode", "legacy") != account_mode:
            return None
        if spec.get("call_hash") and hex_bytes(spec["call_hash"]) != hex_bytes(call_hash):
            return None
        spec["call_hash"] = hex_bytes(call_hash)
        return spec
    return None


async def fetch_call_from_timepoint(
    client,
    *,
    height: int,
    index: int,
) -> Optional[dict[str, Any]]:
    """Recover a multisig inner call from the opening ``as_multi`` extrinsic."""
    try:
        info = await client.block_info(height)
    except ChainError:
        # Pruned or unreachable block (block_info already retried the archive
        # pool); the call spec is simply unrecoverable from this timepoint.
        return None
    if info is None:
        return None
    if index < 0 or index >= len(info.extrinsics):
        return None
    value = info.extrinsics[index]
    if not isinstance(value, dict):
        return None  # the opening extrinsic failed to decode
    outer = value.get("call") or {}
    if outer.get("call_module") != "Multisig":
        return None
    args = {arg.get("name"): arg.get("value") for arg in (outer.get("call_args") or [])}
    if outer.get("call_function") in ("as_multi", "as_multi_safe"):
        inner = args.get("call")
        if inner is None:
            return None
        spec = _call_spec_from_decoded(inner)
        if spec is None:
            return None
        spec["account_mode"] = "safe" if outer.get("call_function") == "as_multi_safe" else "legacy"
        composed = await compose_decoded(client._substrate, inner)
        spec["call_data"] = hex_bytes(composed.data)
        spec["call_hash"] = hex_bytes(composed.call_hash)
        return spec
    if outer.get("call_function") in ("approve_as_multi", "approve_as_multi_safe"):
        return None
    return None


async def list_pending_multisig_ops(client, multisig_address: str) -> list[dict[str, Any]]:
    """All open multisig operations for ``multisig_address``."""
    ops: list[dict[str, Any]] = []
    for key, value in await client.query_map(st.Multisig.Multisigs):
        account = str(key[0]) if isinstance(key, (list, tuple)) else str(key)
        if account != multisig_address:
            continue
        call_hash = key[1] if isinstance(key, (list, tuple)) and len(key) > 1 else None
        if value is None:
            continue
        when = value.get("when") or {}
        approvals = [str(a) for a in value.get("approvals") or []]
        ops.append(
            {
                "call_hash": hex_bytes(call_hash),
                "timepoint": {
                    "height": int(when.get("height", 0)),
                    "index": int(when.get("index", 0)),
                },
                "timepoint_display": f"{int(when.get('height', 0))}:{int(when.get('index', 0))}",
                "depositor": str(value.get("depositor")),
                "deposit_rao": int(value.get("deposit") or 0),
                "approvals": approvals,
            }
        )
    return sorted(ops, key=lambda op: op["timepoint"]["height"], reverse=True)


def _event_payload(entry: Any) -> dict[str, Any]:
    record = entry.value if hasattr(entry, "value") else entry
    if not isinstance(record, dict):
        return {}
    event = record.get("event", record)
    return event if isinstance(event, dict) else {}


def _multisig_event_ids(events: list) -> set[str]:
    ids: set[str] = set()
    for entry in events or []:
        event = _event_payload(entry)
        if event.get("module_id") != "Multisig":
            continue
        event_id = event.get("event_id")
        if event_id:
            ids.add(str(event_id))
    return ids


def multisig_executed(events: list) -> bool:
    """Whether a result's events show the multisig call reached threshold and ran."""
    return "MultisigExecuted" in _multisig_event_ids(events)


def multisig_approval_only(events: list) -> bool:
    """True when a multisig approval landed without executing the inner call."""
    ids = _multisig_event_ids(events)
    if "MultisigExecuted" in ids:
        return False
    return bool(ids & {"NewMultisig", "MultisigApproval"})


def announcement_cancel_completed(events: list, *, still_on_chain: bool) -> bool:
    """Whether a cancel submission actually removed the Proxy announcement.

    A multisig short of threshold returns extrinsic success with only
    ``NewMultisig`` / ``MultisigApproval``. The announcement stays executable
    until later approvals reach ``MultisigExecuted`` and the commitment is gone.
    """
    if multisig_approval_only(events):
        return False
    return not still_on_chain


async def await_pending_visible(
    client,
    signatories: list,
    threshold: int,
    call_hash,
    *,
    attempts: int = 8,
    account_mode: str = "legacy",
) -> None:
    """Block until an approval's pending op is queryable at head.

    Chained approval rounds read ``Multisig.Multisigs`` at head to resolve the
    opening timepoint; the prior submission already waited for inclusion (a
    shielded round waits for the decrypted inner extrinsic), so this loop only
    covers head lag on the RPC node. Gives up quietly after ``attempts`` polls
    — the chain rejects a wrong timepoint rather than double-opening while the
    operation is still pending.
    """
    if not call_hash:
        return
    ms = await client.multisig(signatories, threshold, account_mode=account_mode)
    for _ in range(attempts):
        rows = await list_pending_multisig_ops(client, ms.address)
        if any(row.get("call_hash") == call_hash for row in rows):
            return
        await asyncio.sleep(1.5)


async def _query_pending_multisig(
    client,
    multisig_address: str,
    call_hash: str,
    *,
    raw_call_hash: Any = None,
    attempts: int = 6,
    delay_seconds: float = 0.5,
) -> Optional[dict[str, Any]]:
    """Read pending multisig state, retrying briefly after inclusion."""
    key_candidates: list[Any] = []
    if raw_call_hash is not None:
        key_candidates.append(raw_call_hash)
    key_candidates.append(hex_bytes(call_hash))

    for attempt in range(attempts):
        for key in key_candidates:
            pending = await client.query(st.Multisig.Multisigs, [multisig_address, key])
            if pending:
                return pending
        if attempt + 1 < attempts:
            await asyncio.sleep(delay_seconds)
    return None


async def build_pending_followup(
    client,
    app_ctx,
    *,
    ms,
    threshold: int,
    signatories: list[str],
    signatory_refs: list[str],
    call_hash: str,
    pending: dict[str, Any],
    preset: Optional[str] = None,
    call_spec: Optional[dict[str, Any]] = None,
    signer_role: str = "coldkey",
) -> dict[str, Any]:
    """Build a pending multisig record with optional co-signer commands."""
    labels = signatory_labels(app_ctx, signatory_refs, signatories=signatories)
    approvals = list(pending.get("approvals") or [])
    remaining = [s for s in signatories if s not in approvals]
    call_data = None
    target = None
    params: dict[str, Any] = {}
    args_file = None
    sudo = False
    proxy_for = None
    force_proxy_type = None
    protected_inner = None
    protected_preimage_missing = False
    if call_spec:
        target = call_spec.get("target")
        params = call_spec.get("params") or {}
        args_file = call_spec.get("args_file")
        sudo = bool(call_spec.get("sudo"))
        proxy_for = call_spec.get("proxy_for")
        force_proxy_type = call_spec.get("force_proxy_type")
        call_data = call_spec.get("call_data")
        if target == "Proxy.announce":
            from .. import proxy_announcements as proxy_ann

            committed = params.get("call_hash")
            wanted = hex_bytes(committed) if committed is not None else None
            real = _multiaddress_ss58(params.get("real"))
            matching = []
            for saved in proxy_ann.load_announcements():
                saved_data = saved.get("call_data")
                if (
                    not wanted
                    or not saved_data
                    or str(saved.get("call_hash") or "").lower() != wanted.lower()
                ):
                    continue
                if real and saved.get("real_ss58") != real:
                    continue
                try:
                    digest = (
                        "0x"
                        + blake2b(
                            bytes.fromhex(hex_bytes(saved_data)[2:]), digest_size=32
                        ).hexdigest()
                    )
                except (TypeError, ValueError):
                    continue
                if digest.lower() == wanted.lower():
                    matching.append(saved)
            if matching:
                saved = matching[0]
                protected_inner = {
                    "op": saved.get("inner_op"),
                    "summary": saved.get("summary"),
                    "call_hash": wanted,
                    "call_data": saved.get("call_data"),
                }
            else:
                # The outer multisig call proves only that this hash will be
                # announced. Never emit a one-click co-signer command until
                # this machine has the verified protected-call preimage.
                protected_preimage_missing = True
                target = None

    co_signer_commands = []
    if target:
        addr_to_ref = {addr: labels.get(addr, addr) for addr in signatories}
        for ss58 in remaining:
            name = labels.get(ss58, ss58)
            label = format_signatory_display(ss58, name)
            wallet_label = _replay_wallet_label(addr_to_ref, ss58)
            other_labels = _replay_other_signatory_refs(signatories, addr_to_ref, ss58)
            if other_labels is not None and not _portable_signatory_ref(wallet_label):
                other_labels = None
            backend = _address_book_signer(ss58) or _address_book_signer(name)
            co_signer_commands.append(
                {
                    "ss58": ss58,
                    "label": label,
                    "name": name,
                    "command": build_replay_command(
                        app_ctx,
                        target=target,
                        params=params,
                        args_file=args_file,
                        sudo=sudo,
                        threshold=threshold,
                        signatories=signatories,
                        wallet_label=wallet_label,
                        signer_role=signer_role,
                        preset=preset,
                        other_signatory_labels=other_labels,
                        proxy_for=proxy_for,
                        force_proxy_type=force_proxy_type,
                        signer_backend=backend,
                        account_mode=getattr(ms, "account_mode", "legacy"),
                    ),
                }
            )

    if protected_preimage_missing:
        decode_note = (
            "protected Proxy.announce preimage unavailable on this device; "
            "the outer multisig call exposes only its hash"
        )
        decode_hint = (
            "obtain the protected announcement receipt/call bytes from the initiator, "
            "verify them with `btcli proxy show`, then approve by rerunning the original "
            "protected operation"
        )
    elif co_signer_commands:
        decode_note = None
        decode_hint = None
    else:
        decode_note = (
            "call details unknown — the opening block may be pruned on this RPC node, "
            "the op may have used approve_as_multi (hash only), or local cache may be missing"
        )
        decode_hint = "pass `--call-data 0x..` once, or re-open the op with a current SDK build"

    return {
        "status": "pending",
        "target": target,
        "protected_inner": protected_inner,
        "sudo": sudo,
        "proxy_for": proxy_for,
        "force_proxy_type": force_proxy_type,
        "params": params,
        "approvals": len(approvals),
        "threshold": threshold,
        "call_hash": hex_bytes(call_hash),
        "call_data": call_data,
        "timepoint": pending.get("timepoint"),
        "timepoint_display": pending.get("timepoint_display"),
        "multisig_address": ms.address,
        "account_mode": getattr(ms, "account_mode", "legacy"),
        "multisig_preset": preset,
        "depositor": pending.get("depositor"),
        "depositor_label": (
            format_signatory_display(
                str(pending.get("depositor")),
                labels.get(str(pending.get("depositor"))),
            )
            if pending.get("depositor")
            else None
        ),
        "approvals_so_far": approvals,
        "approval_labels": [format_signatory_display(a, labels.get(a)) for a in approvals],
        "remaining_signatories": remaining,
        "remaining_labels": [format_signatory_display(a, labels.get(a)) for a in remaining],
        "co_signer_commands": co_signer_commands,
        "commands_available": bool(co_signer_commands),
        # Rustc-style split: `note:` states the situation, `hint:` the fix.
        "decode_note": decode_note,
        "decode_hint": decode_hint,
    }


async def multisig_followup_from_composed(
    client,
    app_ctx,
    *,
    call_hash: str,
    call_data: str,
    raw_call_hash: Any = None,
    ms,
    signatories: list[str],
    threshold: int,
    signatory_refs: list[str],
    target: Optional[str],
    params: dict,
    args_file: Optional[str],
    sudo: bool,
    preset: Optional[str],
    signer_role: str,
    result: ExtrinsicResult,
    proxy_for: Optional[str] = None,
    force_proxy_type: Optional[str] = None,
) -> dict[str, Any]:
    """Build co-signer instructions after submitting a multisig approval."""
    call_hash = hex_bytes(call_hash)
    call_data = hex_bytes(call_data)
    call_spec = {
        "target": target,
        "params": params,
        "args_file": args_file,
        "sudo": sudo,
        "proxy_for": proxy_for,
        "force_proxy_type": force_proxy_type,
        "call_data": call_data,
        "call_hash": call_hash,
        "threshold": threshold,
        "signatories": signatories,
        "multisig_address": ms.address,
        "account_mode": getattr(ms, "account_mode", "legacy"),
        "multisig_preset": preset,
        "network": app_ctx.network,
    }
    if target:
        # A spec without a target can't produce co-signer commands; caching it
        # would shadow a later, successful decode (cache hits return early).
        cfg.save_multisig_cache_entry(call_hash, call_spec)

    if multisig_executed(result.events):
        return {
            "status": "executed",
            "target": target,
            "sudo": sudo,
            "proxy_for": proxy_for,
            "call_hash": call_hash,
            "call_data": call_data,
            "multisig_address": ms.address,
            "account_mode": getattr(ms, "account_mode", "legacy"),
            "multisig_preset": preset,
        }

    pending = await _query_pending_multisig(
        client,
        ms.address,
        call_hash,
        raw_call_hash=raw_call_hash,
    )
    if not pending:
        for row in await list_pending_multisig_ops(client, ms.address):
            if row["call_hash"] == call_hash:
                pending = {
                    "when": row["timepoint"],
                    "approvals": row["approvals"],
                    "depositor": row["depositor"],
                }
                break

    if not pending:
        if _multisig_event_ids(result.events):
            pending_row = {
                "approvals": [],
                "depositor": None,
                "timepoint": {"height": 0, "index": 0},
                "timepoint_display": "?",
            }
            followup = await build_pending_followup(
                client,
                app_ctx,
                ms=ms,
                threshold=threshold,
                signatories=signatories,
                signatory_refs=signatory_refs,
                call_hash=call_hash,
                pending=pending_row,
                preset=preset,
                call_spec=call_spec,
                signer_role=signer_role,
            )
            followup["decode_note"] = (
                "approval recorded on-chain but pending state is not visible yet"
            )
            followup["decode_hint"] = "run `btcli multisig pending` to inspect co-signer commands"
            return followup
        return {
            "status": "submitted",
            "target": target,
            "sudo": sudo,
            "proxy_for": proxy_for,
            "call_hash": call_hash,
            "call_data": call_data,
            "multisig_address": ms.address,
            "account_mode": getattr(ms, "account_mode", "legacy"),
            "multisig_preset": preset,
            "decode_note": "approval submitted but pending state is not visible yet",
            "decode_hint": "run `btcli multisig pending` shortly to inspect co-signer commands",
        }

    when = pending.get("when") or {}
    pending_row = {
        "approvals": [str(a) for a in pending.get("approvals") or []],
        "depositor": str(pending.get("depositor")),
        "timepoint": {
            "height": int(when.get("height", 0)),
            "index": int(when.get("index", 0)),
        },
        "timepoint_display": f"{int(when.get('height', 0))}:{int(when.get('index', 0))}",
    }
    return await build_pending_followup(
        client,
        app_ctx,
        ms=ms,
        threshold=threshold,
        signatories=signatories,
        signatory_refs=signatory_refs,
        call_hash=call_hash,
        pending=pending_row,
        preset=preset,
        call_spec=call_spec,
        signer_role=signer_role,
    )


def _match_multisig_book(
    app_ctx, signatories: list[str], threshold: int, *, account_mode="legacy"
) -> tuple[Optional[str], Optional[list[str]]]:
    """The saved multisig entry (name, refs) matching a signer set, if any."""
    wanted = set(signatories)
    for entry in cfg.load_multisigs():
        if (
            entry.get("account_mode", "legacy") != account_mode
            or int(entry.get("threshold") or 0) != threshold
        ):
            continue
        refs = list(entry.get("signatories") or [])
        resolved = {_soft_resolve_coldkey(app_ctx, ref) for ref in refs}
        if resolved == wanted:
            return str(entry.get("name")), refs
    return None, None


async def multisig_followup_for_intent(
    client,
    app_ctx,
    *,
    intent,
    result: ExtrinsicResult,
    signer_address: str,
) -> Optional[dict[str, Any]]:
    """Co-signer followup after a `tx multisig-approve` / `tx multisig-execute`.

    The intent's build surfaced the inner call's hash and SCALE bytes into
    ``result.data``; from those the call spec is decoded, cached locally, and
    turned into the same pending record (timepoint, approvals, ready-to-run
    co-signer commands) the `call --multisig` path produces.
    """
    call_hash = result.data.get("multisig_call_hash")
    call_data = result.data.get("multisig_call_data")
    threshold = int(getattr(intent, "threshold", 1) or 1)
    if not call_hash or not call_data or threshold < 2:
        return None
    signatories = list(dict.fromkeys([*intent.other_signatories, signer_address]))
    account_mode = getattr(intent, "account_mode", "legacy")
    ms = await client.multisig(signatories, threshold, account_mode=account_mode)
    preset, refs = _match_multisig_book(app_ctx, signatories, threshold, account_mode=account_mode)
    spec = await decode_call_data(client, call_data)
    return await multisig_followup_from_composed(
        client,
        app_ctx,
        call_hash=call_hash,
        call_data=call_data,
        ms=ms,
        signatories=signatories,
        threshold=threshold,
        signatory_refs=refs if refs is not None else signatories,
        target=(spec or {}).get("target"),
        params=(spec or {}).get("params") or {},
        args_file=None,
        sudo=bool((spec or {}).get("sudo")),
        preset=preset,
        signer_role=intent.signer,
        result=result,
        proxy_for=(spec or {}).get("proxy_for"),
        force_proxy_type=(spec or {}).get("force_proxy_type"),
    )


async def list_pending_with_commands(
    client,
    app_ctx,
    *,
    ms,
    threshold: int,
    signatories: list[str],
    signatory_refs: list[str],
    preset: Optional[str] = None,
    call_hash_filter: Optional[str] = None,
    call_data: Optional[str] = None,
) -> list[dict[str, Any]]:
    """List pending multisig ops with co-signer commands when call details are known."""
    rows = await list_pending_multisig_ops(client, ms.address)
    if call_hash_filter:
        wanted = hex_bytes(call_hash_filter)
        rows = [row for row in rows if row["call_hash"] == wanted]

    results: list[dict[str, Any]] = []
    for row in rows:
        data_override = None
        if call_data and call_hash_filter and row["call_hash"] == hex_bytes(call_hash_filter):
            data_override = call_data
        spec = await resolve_call_spec(
            client,
            call_hash=row["call_hash"],
            call_data=data_override,
            timepoint=row.get("timepoint"),
            multisig_address=ms.address,
            account_mode=getattr(ms, "account_mode", "legacy"),
        )
        if spec and data_override:
            cfg.save_multisig_cache_entry(
                row["call_hash"],
                {
                    **spec,
                    "call_hash": row["call_hash"],
                    "threshold": threshold,
                    "signatories": signatories,
                    "multisig_address": ms.address,
                    "account_mode": getattr(ms, "account_mode", "legacy"),
                    "multisig_preset": preset,
                    "network": app_ctx.network,
                },
            )
        results.append(
            await build_pending_followup(
                client,
                app_ctx,
                ms=ms,
                threshold=threshold,
                signatories=signatories,
                signatory_refs=signatory_refs,
                call_hash=row["call_hash"],
                pending=row,
                preset=preset,
                call_spec=spec,
            )
        )
    return results
