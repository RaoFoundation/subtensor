"""Shared per-invocation state and the single place chain work is executed.

The top-level callback builds one ``AppContext`` and stashes it on the Typer
context. Every command pulls global options (network, wallet, output mode) from
it instead of redeclaring them, and runs all its chain work through
``AppContext.run`` so connection lifecycle and error handling live in one place.
"""

from __future__ import annotations

import asyncio
import contextlib
import functools
import json
import sys
from dataclasses import dataclass, field, replace
from dataclasses import fields as dataclass_fields
from types import SimpleNamespace
from typing import Any, Awaitable, Callable, Optional, TypeVar

import typer
from rich.markup import escape

from .. import config as cfg
from .. import wallets
from .._generated import runtime_apis, storage
from ..balance import Balance
from ..client import Client
from ..extension.client import BridgeError
from ..intents.base import Intent
from ..intents.registration import (
    BurnedRegister,
    ClaimRootWithHotkey,
    _registration_split_suffix,
    needs_explicit_burn_limit,
    neuron_registration_split,
)
from ..intents.staking import _root_claimable_rao
from ..ledger import LedgerError, LedgerSigner
from ..receiving import is_receiving_address, parse_recipient, receiving_address
from ..result import (
    REMEDIATION,
    SHIELD_TIMING_ERRORS,
    BittensorError,
    ChainError,
    ErrorCode,
    ExtrinsicResult,
    PolicyError,
    RpcConnectionError,
    RpcPolicyError,
)
from ..settings import error_docs_url
from ..shielding import ensure_shield_fallback_allowed
from ..signing import public_view, resolve_signer
from ..vault import VaultSigner
from ..wallets import is_bittensor_address
from . import multisig_helpers as ms_helpers
from .output import STYLE_WARNING, Output, record_rows
from .registration import confirm_registration_sponsorship

T = TypeVar("T")


def address_cli_name(param: str) -> str:
    """CLI flag for a param resolved by ``resolve_address`` (drops the ``_ss58`` suffix)."""
    base = param[: -len("_ss58")] if param.endswith("_ss58") else param.replace("_ss58", "")
    return "--" + base.replace("_", "-")


def ss58_param_help(param: str, *, wallet_default: bool = True) -> str:
    """Help text for an address-typed CLI option (see AppContext.resolve_address).

    ``wallet_default=False`` is for an own-key param that must be given rather than
    falling back to the wallet (a gamma deposit's hotkey).
    """
    book = "address-book or proxy-book name, "
    if "hotkey" in param:
        text = f"receiving address or ss58, {book}or a local hotkey name (HOTKEY or WALLET/HOTKEY)."
        if param == "hotkey_ss58" and wallet_default:
            text += " Defaults to your wallet's hotkey."
    else:
        text = (
            f"receiving address or ss58, {book}saved multisig name, "
            "or a local wallet name (uses its coldkey)."
        )
        if param in ("dest_ss58", "dest_coldkey_ss58"):
            text = (
                "Destination account (a coldkey, not a hotkey): receiving address or ss58, "
                f"{book}saved multisig name, or a local wallet name. "
                "Omit this flag on a terminal to pick from the address book."
            )
        elif param == "coldkey_ss58" and wallet_default:
            text += " Defaults to your wallet's coldkey."
    return text


# Short context-stage titles for the ops users see most. Everything else
# becomes the op name with underscores as spaces ("set children").
_REVIEW_TITLES = {
    "claim_root": "Claim",
    "claim_root_with_hotkey": "Claim",
    "stake_into_basket": "Allocate",
    "swap_basket": "Swap",
    "add_stake": "Stake",
    "add_stake_limit": "Stake",
    "remove_stake": "Unstake",
    "remove_stake_limit": "Unstake",
    "unstake_all": "Unstake",
    "unstake_all_alpha": "Unstake",
    "transfer": "Transfer",
    "transfer_all": "Transfer",
    "swap_stake": "Swap",
    "move_stake": "Move",
    "move_swap_stake": "Move",
    "transfer_stake": "Transfer stake",
    "root_register": "Register",
    "burned_register": "Register",
    "register_subnet": "Register",
    "set_weights": "Weights",
    "commit_weights": "Weights",
    "reveal_weights": "Weights",
    "stake_burn": "Burn",
    "fund_evm_key": "Fund",
    "associate_evm_key": "Associate",
}


def _review_title(op: str) -> str:
    """Context-stage heading for an intent op."""
    if op in _REVIEW_TITLES:
        return _REVIEW_TITLES[op]
    return op.replace("_", " ").capitalize()


_ALPHA_FEE_OPS = frozenset(
    {
        "remove_stake",
        "remove_stake_limit",
        "remove_stake_full_limit",
        "unstake_all",
        "unstake_all_alpha",
        "move_stake",
        "move_stake_limit",
        "transfer_stake",
        "transfer_stake_and_hotkey",
        "swap_stake",
        "swap_stake_limit",
        "swap_hotkey",
        "swap_hotkey_v2",
        "recycle_alpha",
        "burn_alpha",
    }
)


def _is_lending_intent(intent) -> bool:
    """Whether the intent dispatches a `Lending` pallet call."""
    return any(pallet == "Lending" for pallet, _call in getattr(intent, "wraps", ()))


def _can_pay_fee_in_alpha(intent, proxy_for: Optional[str], account_registration: bool) -> bool:
    """Whether the bare unshielded call can pay fees in alpha via pallet_transaction_fee.

    Registering an account batches the call, and a batch pays in TAO.
    """
    if proxy_for not in (None, "self") or account_registration:
        return False
    if getattr(intent, "claim", False):
        return False
    return getattr(intent, "op", None) in _ALPHA_FEE_OPS


@dataclass(frozen=True)
class ResolvedAddress:
    """A locally resolved account reference and how it was resolved."""

    address: str
    source: str
    name: Optional[str] = None

    @property
    def account(self) -> str:
        """The chain account, without discarding the receiving address in this object."""
        return parse_recipient(self.address).account


@dataclass
class _ProtectedPreviewIntent(Intent):
    """Preview a delayed call from its pure without pretending it is an instant proxy.

    Only the semantic dispatch origin changes. The selected wallet still quotes
    fees, and any multisig adapter and the inner intent's safety policy survive.
    This adapter is used exclusively by the dry-run planner.
    """

    inner: Intent
    dispatch_origin: str

    def __post_init__(self):
        self.__dict__.update(op=self.inner.op, signer=self.inner.signer)

    def __getattr__(self, name):
        return getattr(self.inner, name)

    def origin_view(self, substrate, wallet):
        from ..executor import _OriginView

        return _OriginView(self.dispatch_origin, wallet=wallet)

    def semantic_intent(self):
        return self.inner.semantic_intent()

    async def build(self, substrate, wallet):
        return await self.inner.build(substrate, wallet)

    async def wrap_call(self, substrate, wallet, call):
        return await self.inner.wrap_call(substrate, wallet, call)

    async def preflight(self, substrate, dispatch_origin, fee_payer, *, call=None):
        from ..executor import _coerce_addresses
        from ..hashed import prepare_recipient_intent

        prepared, _recipients = await prepare_recipient_intent(
            substrate, await _coerce_addresses(substrate, self.inner)
        )
        return await prepared.preflight(substrate, dispatch_origin, fee_payer, call=call)

    def summary(self):
        return self.inner.summary()

    def spend(self):
        return self.inner.spend()

    def touches_netuids(self):
        return self.inner.touches_netuids()

    def affects_all_subnets(self):
        return self.inner.affects_all_subnets()

    def requires_build_for_policy(self):
        return self.inner.requires_build_for_policy()

    def to_dict(self):
        return self.inner.to_dict()


@dataclass
class AppContext:
    network: str
    wallet_name: str
    hotkey_name: str
    wallet_path: str
    assume_yes: bool
    dry_run: bool
    output: Output
    # Tri-state MEV shielding override (--mev-shield/--no-mev-shield). None
    # falls through to the persistent `mev_shield` config value, then to the
    # intent's own default, extended by any composed account registration.
    mev_shield: Optional[bool] = None
    # Global --proxy-for / --force-proxy-type (tx-tier). None falls through to
    # the persistent `proxy_for` config value, then to a direct signature.
    # The sentinel ``self`` bypasses that default.
    proxy_for: Optional[str] = None
    force_proxy_type: Optional[str] = None
    # --proxied-carrier: wrap the MEV-shield carrier in Proxy.proxy for the
    # dispatch proxy too, so the real's RealPaysFee opt-in covers its fee.
    proxied_carrier: bool = False
    # Whether --wallet/-w (or BT_WALLET) was passed explicitly, as opposed to
    # wallet_name being the config/built-in default. Wallet-scoped commands use
    # this to decide whether the target wallet still needs confirming.
    wallet_given: bool = False
    # Same for --wallet-hotkey/-H (or BT_WALLET_HOTKEY): hotkey-scoped commands
    # confirm the hotkey name when it was only defaulted.
    hotkey_given: bool = False
    # When ``-w`` named a saved multisig and submit rewrote the intent, the
    # multisig book name lives here while ``wallet_name`` is the local member
    # coldkey that actually signs.
    multisig_wallet_name: Optional[str] = None
    # ``--signatory``: which member wallet signs when ``-w`` names a saved
    # multisig (replaces the interactive member picker).
    signatory_wallet: Optional[str] = None
    # Every --signatory value in order. More than one chains sequential
    # approvals — one full submission per member — in a single invocation.
    signatory_wallets: list = field(default_factory=list)
    # True while the multi-approval driver is iterating, so the per-round
    # ``submit`` calls take the ordinary single-signer path.
    _multisig_rounds_active: bool = False
    # Cache the protected-account chain identity for this selected endpoint.
    _protected_chain: Optional[tuple[str, str]] = field(default=None, repr=False)
    # Round 1's inner call bytes (0x-hex SCALE). Later rounds approve exactly
    # these bytes instead of rebuilding the semantic call, because a rebuild
    # is not always byte-stable (e.g. timelock-encrypted weight commits) and
    # a drifted hash would open a second operation instead of approving the
    # first.
    _rounds_call_data: Optional[str] = None
    # Position (0-based) and total of the current chained-approval round;
    # None outside a chained run. Intermediate rounds render one line instead
    # of the full receipt — the receipt and co-signer followup print once,
    # after the final round.
    _rounds_index: Optional[int] = None
    _rounds_total: Optional[int] = None
    # Diagnostic log verbosity (-v count); kept so per-command --quiet/--verbose
    # overrides can reconfigure logging without losing the root-level setting.
    verbosity: int = 0
    wallet_password_file: Optional[str] = None
    macos_password: bool = False
    keychain_password: bool = False
    # Connection resilience: comma-separated endpoint pools ("none" pins the
    # client to its primary endpoint; unset uses the network's public defaults).
    fallback_endpoints: Optional[str] = None
    archive_endpoints: Optional[str] = None
    retry_forever: bool = False
    signer_backend: Optional[str] = None
    signer_address: Optional[str] = None
    extension_source: Optional[str] = None
    extension_bridge_url: Optional[str] = None
    extension_browser: Optional[str] = None
    # Ledger derivation path (m/44'/354'/account'/0'/index').
    ledger_account: int = 0
    ledger_index: int = 0
    _extension_selection: Optional[object] = None
    _extension_bridge_ws_url: Optional[str] = None
    _ledger_signer: Optional[object] = None
    _vault_signer: Optional[VaultSigner] = None
    _vault_crypto_type: int = 1
    # Preserve the reference that supplied external signer metadata (e.g. an
    # Ed25519 Vault public wallet) when an operation pins its selected account.
    _external_signer_ref: Optional[str] = None
    # Multisig names currently being derived by ``resolve_address`` — breaks
    # the recursion when a saved multisig lists itself among its signatories.
    _resolving_multisigs: set = field(default_factory=set)
    # Explicit per-invocation authorization; never persisted as a wallet default.
    max_registration_deposit: Optional[Balance] = None
    # Optional ceiling for an automatic protected-account controller refill.
    max_controller_refill: Optional[Balance] = None
    # Per-invocation opt-out; --yes otherwise retains its documented auto-refill behavior.
    no_controller_refill: bool = False

    def reset_extension_session(self) -> None:
        self._extension_selection = None
        self._extension_bridge_ws_url = None

    def rounds_intermediate(self) -> bool:
        """True while a chained-approval round other than the last is submitting."""
        return (
            self._rounds_index is not None
            and self._rounds_total is not None
            and self._rounds_index < self._rounds_total - 1
        )

    def wallet(self):
        """Open the configured wallet handle (no key unlock; that happens on signing)."""
        return wallets.open_wallet(self.wallet_name, self.hotkey_name, self.wallet_path)

    def wallet_address(self, public) -> str:
        """Display/share complete receiving information using public metadata only."""
        if not wallets.is_hashed_account_key(public):
            return public.ss58_address
        return receiving_address(public)

    def identity_address(self, address: str) -> str:
        """Resolve account identity from SS58 or a complete receiving descriptor."""
        recipient = parse_recipient(address)
        return recipient.account

    def resolve_account(self, param: str, value: Optional[str]) -> Optional[str]:
        """Resolve an identity consumer; payments must keep using resolve_address."""
        address = self.resolve_address(param, value)
        try:
            return self.identity_address(address) if address is not None else None
        except ValueError as error:
            self.output.error(str(error))
            raise typer.Exit(1)

    def uses_extension_signer(self) -> bool:
        return (self.signer_backend or "").strip().lower() == "extension"

    def uses_ledger_signer(self) -> bool:
        return (self.signer_backend or "").strip().lower() == "ledger"

    def uses_vault_signer(self) -> bool:
        return (self.signer_backend or "").strip().lower() == "vault"

    def uses_external_signer(self) -> bool:
        """The signing key lives outside the local wallet files (extension,
        Ledger, or Polkadot Vault), so wallet confirmation and wallet-derived
        addressing don't apply."""
        return self.uses_extension_signer() or self.uses_ledger_signer() or self.uses_vault_signer()

    def resolve_dispatch_proxy(self, explicit: Optional[str] = None) -> Optional[str]:
        """Resolve the Proxy.proxy target for this submission.

        Order: the ``explicit`` argument (or ``--proxy-for``), then the
        persistent ``proxy_for`` config. The sentinel ``self`` signs directly
        and skips the config default.
        """
        raw = self.proxy_for if explicit is None else explicit
        if raw == "self":
            return None
        if raw is None:
            configured = cfg.get("proxy_for")
            if not configured:
                return None
            if configured == "self":
                return None
            self.output.message(
                f"[dim]dispatching via configured proxy_for {configured!r} "
                "— pass `--proxy-for self` to sign directly[/dim]"
            )
            return self.resolve_address("proxy_for", str(configured))
        return self.resolve_address("proxy_for", raw)

    def resolve_preparation_proxy(
        self, explicit: Optional[str] = None, *, signer: str = "coldkey"
    ) -> Optional[str]:
        """Select the effective account for reads before preparing a transaction.

        This includes a protected pure for ordinary coldkey operations, while
        leaving submission options untouched so its delay still applies.
        Explicit/context/configured proxy choices, including ``self``, take
        precedence just as they do in ``submit``. Hotkey operations retain
        their own account unless the user explicitly requests proxy dispatch.
        """
        proxy = (
            self.resolve_dispatch_proxy()
            if explicit is None
            else self.resolve_dispatch_proxy(explicit)
        )
        if proxy is not None:
            return proxy
        if (
            signer == "hotkey"
            or explicit is not None
            or self.proxy_for is not None
            or cfg.get("proxy_for")
        ):
            return None
        from .protected import _get_protected_record

        record = _get_protected_record(self, require_ready=True) if self.wallet_name else None
        return record["protected_ss58"] if record is not None else None

    def resolve_mev_shield(
        self,
        *,
        default: bool = False,
        required: bool = False,
        op: str = "this call",
    ) -> tuple[bool, bool]:
        """Resolve whether this submission is MEV-shielded.

        Order: required intents cannot opt out; then ``--mev-shield`` /
        ``--no-mev-shield``; then ``btcli config set mev_shield``; then
        ``default`` (True for stake add/remove/move/transfer and other
        pool-trading ops and account registration). Returns ``(shield, forced)``. ``forced`` is True
        when the user or a required intent demanded shielding — those paths
        fail instead of falling back to clear submission.
        """
        configured = cfg.get("mev_shield")
        if required:
            if self.mev_shield is False or configured is False:
                self.output.error(
                    f"{op} must be submitted MEV-shielded",
                    help=(
                        "collateral / burned-registration AMM fills cannot run "
                        "unshielded; omit --no-mev-shield"
                    ),
                )
                raise typer.Exit(2)
            return True, True
        if self.mev_shield is not None:
            return bool(self.mev_shield), bool(self.mev_shield)
        if configured is not None:
            return bool(configured), bool(configured)
        return bool(default), False

    async def _prepare_two_stage_signer(self, signer) -> None:
        """Tell the user a shielded submit needs two approvals, each within ~20 s.

        The executor sets ``shield_stage`` and calls Vault ``warm_up`` as a
        fallback. Warming Vault here too starts the camera before compose,
        so the 8-block era does not begin while the page is still opening.
        """
        if self.uses_vault_signer():
            self.output.message(
                "MEV-shielded vault signing: two scans, each within ~20 seconds of "
                "its QR — have the phone unlocked with Vault's scanner open"
            )
            warm_up = getattr(signer, "warm_up", None)
            if callable(warm_up):
                await warm_up()
            return
        if self.uses_extension_signer():
            self.output.message(
                "MEV-shielded extension signing: two approvals, each within "
                "~20 seconds — have the extension unlocked"
            )
            return
        if self.uses_ledger_signer():
            self.output.message(
                "MEV-shielded Ledger signing: two approvals on the device, each "
                "within ~20 seconds; the second follows shortly — keep the "
                "Polkadot app open"
            )

    def ledger_signer(self):
        """Connect to the Ledger (once per invocation) and return the signer.

        Fails with a clean error when no device is reachable or the Polkadot
        app isn't open.
        """
        if self._ledger_signer is None:
            signer = LedgerSigner(account=self.ledger_account, index=self.ledger_index)
            expected = self.external_signer_address()
            if expected and signer.ss58_address != expected:
                self.output.error(
                    f"Ledger derived {signer.ss58_address} but this approval needs {expected}",
                    help="pass --ledger-account / --ledger-index for that member, "
                    "or approve in a separate invocation",
                )
                raise typer.Exit(2)
            if not self.output.quiet and not self.output.json_mode:
                self.output.message(
                    f"using ledger account {signer.ss58_address} "
                    f"(m/44'/354'/{self.ledger_account}'/0'/{self.ledger_index}')"
                )
            self._ledger_signer = signer
        return self._ledger_signer

    def _resolve_signer_account_ref(self, ref: str) -> Optional[str]:
        """Resolve a signer identity to ss58: raw address, address-book name, or wallet."""
        if is_receiving_address(ref):
            parse_recipient(ref)
            if self.uses_vault_signer():
                self._vault_account_address(None)
            raise ValueError("hashed receiving addresses cannot use an external signer backend")
        if is_bittensor_address(ref):
            return str(ref)
        booked = cfg.get_address(ref)
        if booked:
            if is_receiving_address(booked):
                parse_recipient(booked)
                if self.uses_vault_signer():
                    self._vault_account_address(None)
                raise ValueError("hashed receiving addresses cannot use an external signer backend")
            return booked
        try:
            public = wallets.open_wallet(name=ref, path=self.wallet_path).coldkeypub
        except Exception:
            return None
        if self.uses_vault_signer():
            return self._vault_account_address(public)
        return public.ss58_address

    def _vault_account_address(self, public) -> str:
        if public is None or public.crypto_type not in (0, 1):
            raise ValueError(
                "Polkadot Vault signing supports standard sr25519/ed25519 accounts only; "
                "use --signer wallet (or --signatory NAME=wallet) for hashed "
                "members. A standard Vault account can still co-sign the same multisig."
            )
        self._vault_crypto_type = public.crypto_type
        return public.ss58_address

    def external_signer_address(self) -> Optional[str]:
        """The account the external backend signs with, without device/browser I/O.

        Resolution order: ``--signer-address`` (raw ss58 or an address-book
        name), ``--signatory`` when ``-w`` is a saved multisig (the member
        name *is* the signing account), the persisted ``signer_address``
        config value, then — for the vault backend — the configured wallet's
        coldkeypub (a pubkey-only wallet is the natural companion to a
        Vault-held key). Returns None when no external backend is active or
        nothing resolves; extension account picking and Ledger derivation
        happen later, at signing time.
        """
        if not self.uses_external_signer():
            return None
        self._vault_crypto_type = 1
        self._external_signer_ref = None

        def resolve(ref):
            address = self._resolve_signer_account_ref(ref)
            if address:
                self._external_signer_ref = ref
            return address

        # An explicit --signer-address that does not resolve must not fall
        # through to --signatory or config: that would hide a typo.
        if self.signer_address:
            return resolve(self.signer_address)
        if self.signatory_wallet:
            address = resolve(self.signatory_wallet)
            if address:
                return address
        configured = cfg.get("signer_address")
        if configured:
            address = resolve(str(configured))
            if address:
                return address
        if self.uses_vault_signer():
            try:
                public = self.wallet().coldkeypub
            except Exception:
                return None
            address = self._vault_account_address(public)
            self._external_signer_ref = self.wallet_name
            return address
        return None

    def vault_signer(self) -> VaultSigner:
        """The Polkadot Vault (QR) signer for this invocation (built once).

        The signing address comes from :meth:`external_signer_address`.
        Nothing opens until the transport actually asks for a signature.
        """
        if self._vault_signer is None:
            address = self.external_signer_address()
            if not address:
                raw = self.signer_address or self.signatory_wallet or cfg.get("signer_address")
                if raw:
                    self.output.error(
                        f"{raw!r} is not a valid ss58 address or known address-book name",
                        help="pass --signatory <member> (when -w is a multisig), "
                        "--signer-address <ss58 or name>, or a wallet whose "
                        "coldkeypub matches the key held in Polkadot Vault",
                    )
                else:
                    self.output.error(
                        "the vault signer needs an account address",
                        help="pass --signatory <member> when -w is a multisig, "
                        "or --signer-address <ss58 or name>",
                    )
                raise typer.Exit(2)
            signer = VaultSigner(
                address,
                crypto_type=self._vault_crypto_type,
                browser=self._extension_browser_choice(),
                # Same heuristic as the extension bridge: only pop a browser
                # tab for a human at a terminal.
                open_browser=not self.output.quiet and sys.stderr.isatty(),
                on_status=self.output.message,
            )
            if not self.output.quiet and not self.output.json_mode:
                self.output.message(f"now signing with Polkadot Vault account {address}")
            self._vault_signer = signer
        return self._vault_signer

    async def extension_signer(self, *, pick_account: bool = False):
        """Connect to the bridge and return an extension-backed signer."""
        import sys

        from .. import config
        from ..extension import ensure_bridge, open_extension_signer, select_extension_account

        if pick_account or self._extension_selection is None:
            if not self.output.quiet:
                self.output.message(
                    "starting fresh extension bridge — authorize your wallet in the "
                    "browser when it opens"
                )

            url = await ensure_bridge(
                bridge_url=self.extension_bridge_url,
                open_browser=not self.output.quiet and sys.stderr.isatty(),
                browser=self._extension_browser_choice(),
                fresh=True,
                on_waiting=lambda http_url, status: self.output.message(
                    f"waiting for extension authorization in browser… ({http_url})"
                ),
            )
            self._extension_bridge_ws_url = url

            def _remember(account) -> None:
                config.set_value("signer_address", account.address)

            pinned_address = self.signer_address
            saved_address = config.get("signer_address")
            self._extension_selection = await select_extension_account(
                url,
                address=pinned_address,
                source=self.extension_source,
                interactive=(
                    pinned_address is None and sys.stdin.isatty() and not self.output.json_mode
                ),
                default_address=saved_address if pinned_address is None else None,
                on_picked=_remember,
            )
            if not self.output.quiet and not self.output.json_mode:
                picked = self._extension_selection.account
                reused = pinned_address is None and picked.address == saved_address
                self.output.message(
                    f"using extension account {picked.name} ({picked.address}, {picked.source})"
                    + (
                        " [dim]— saved default; pass --signer-address to switch[/dim]"
                        if reused
                        else ""
                    )
                )
        elif self._extension_bridge_ws_url is None:
            self._extension_bridge_ws_url = await ensure_bridge(
                bridge_url=self.extension_bridge_url,
                open_browser=False,
                browser=self._extension_browser_choice(),
            )

        assert self._extension_bridge_ws_url is not None
        assert self._extension_selection is not None
        return await open_extension_signer(self._extension_bridge_ws_url, self._extension_selection)

    def _extension_browser_choice(self) -> Optional[str]:
        from .. import config

        return self.extension_browser or config.get("extension_browser")

    async def resolve_signing_wallet(self, role: str = "coldkey", *, pick_account: bool = False):
        """Return the configured signer for ``role`` (local wallet, extension,
        Ledger, or Polkadot Vault).

        With an external backend the selected account *is* the signing key for
        either role — for hotkey intents, pick the account holding the hotkey.
        """
        backend = (self.signer_backend or "wallet").strip().lower()
        if backend not in ("wallet", "extension", "ledger", "vault"):
            self.output.error(
                f"unknown signing backend {self.signer_backend!r}",
                help="--signer takes wallet, extension, ledger, or vault",
            )
            raise typer.Exit(2)
        if self.uses_extension_signer():
            return await self.extension_signer(pick_account=pick_account)
        if self.uses_ledger_signer():
            return self.ledger_signer()
        if self.uses_vault_signer():
            return self.vault_signer()
        return self.signer(role)

    def signer(self, role: str = "coldkey"):
        """Signing handle with configured password sources (macOS dialog, Keychain, file)."""
        from ..pq_migration import PqMigrationSigner, is_pq_wallet
        from ..signing import WalletSigner

        wallet = self.wallet()
        if is_pq_wallet(wallet, role):
            return PqMigrationSigner(
                wallet,
                role=role,
                password_file=self.wallet_password_file,
                macos_prompt=self.macos_password,
                keychain=self.keychain_password,
            )
        if not (self.macos_password or self.keychain_password or self.wallet_password_file):
            return wallet
        return WalletSigner(
            wallet,
            role,
            password_file=self.wallet_password_file,
            macos_prompt=self.macos_password,
            keychain=self.keychain_password,
        )

    def resolve_address_ref(self, param: str, value: str) -> ResolvedAddress:
        """Resolve one explicit account reference without prompting or exiting.

        This is the canonical lookup path shared by ordinary CLI flags and
        account values nested inside raw-call / intent JSON. Callers own error
        presentation; lookup failures from local wallet access are allowed to
        propagate with their original context.
        """
        kind = "hotkey" if "hotkey" in param else "coldkey"
        if is_receiving_address(value):
            recipient = parse_recipient(value)
            booked = next(
                (e["name"] for e in cfg.load_addresses() if e.get("address") == recipient.address),
                None,
            )
            return ResolvedAddress(recipient.address, "receiving address", booked)
        if is_bittensor_address(value):
            booked = next(
                (e["name"] for e in cfg.load_addresses() if e.get("address") == value), None
            )
            return ResolvedAddress(value, "ss58 address", booked)

        booked = cfg.get_address(value)
        if booked:
            return ResolvedAddress(
                parse_recipient(booked).address, f"address-book entry {value!r}", value
            )

        proxy_entry = cfg.get_proxy(value)
        proxied = proxy_entry.get("address") if proxy_entry else None
        if isinstance(proxied, str) and proxied:
            return ResolvedAddress(proxied, f"proxy-book entry {value!r}", value)

        if kind == "coldkey":
            derived = self._saved_multisig_address(value)
            if derived:
                return ResolvedAddress(derived, f"saved multisig {value!r}", value)

        if kind == "hotkey":
            wallet_name, _, hotkey = value.rpartition("/")
            handle = wallets.open_wallet(wallet_name or self.wallet_name, hotkey, self.wallet_path)
            return ResolvedAddress(
                self.wallet_address(public_view(handle, "hotkey")), f"hotkey {value!r}", value
            )

        public = wallets.open_wallet(name=value, path=self.wallet_path).coldkeypub
        address = self.wallet_address(public)
        return ResolvedAddress(address, f"wallet {value!r}", value)

    def resolve_address(
        self, param: str, value: Optional[str], *, flag: Optional[str] = None
    ) -> Optional[str]:
        """Resolve a CLI account reference while preserving complete receiving information.

        Six accepted forms:
        - a raw ss58 address: used as-is;
        - an address-book name (``btcli addr NAME SS58``);
        - a proxy-book name (``btcli proxy book add``);
        - a saved multisig name (``btcli multisig add``), coldkey params only:
          resolved to the derived multisig account address, so a multisig
          behaves like a wallet for read-only queries;
        - a local key reference: hotkey params take ``HOTKEY`` (in the configured
          wallet) or ``WALLET/HOTKEY``; coldkey params take a ``WALLET`` name
          (resolved to its coldkey);
        - omitted: only the canonical ``hotkey_ss58`` / ``coldkey_ss58`` params
          fall back to the configured wallet's own key (or its multisig address
          when ``-w`` names a saved multisig). Destination-style params
          (``--dest``, ``--destination-hotkey``, ...) never default.
        """
        kind = "hotkey" if "hotkey" in param else "coldkey"
        if value is None and param in ("coldkey_ss58", "hotkey_ss58"):
            # Inline import: prompt.py imports AppContext from this module, so a
            # top-level import here would be circular.
            from .prompt import confirm_wallet

            # These keys are command *targets*, never signers, so a pasted ss58
            # or address-book name is accepted and used directly (the key does
            # not have to exist locally).
            value = confirm_wallet(
                self,
                help_text=f"Wallet whose {kind} this command targets.",
                require_coldkey=param == "coldkey_ss58",
                hotkey_help=("Hotkey this command targets." if param == "hotkey_ss58" else None),
                accept_address=True,
            )
        if value is not None:
            try:
                resolved = self.resolve_address_ref(param, value)
            except typer.Exit:
                raise
            except Exception as error:
                self.output.error(
                    f"cannot resolve {flag or address_cli_name(param)} {value!r}: {error}"
                )
                raise typer.Exit(1)
            self.output.name_address(resolved.address, resolved.name)
            self.output.classify_address(resolved.address, kind)
            return resolved.address
        try:
            if param == "hotkey_ss58":
                address = self.wallet_address(public_view(self.wallet(), "hotkey"))
                self.output.name_address(address, f"{self.wallet_name}/{self.hotkey_name}")
                self.output.classify_address(address, "hotkey")
                return address
            if param == "coldkey_ss58":
                # Same precedence as the write path: `-w <multisig>` means
                # the multisig account, even if a wallet dir shares the name.
                derived = self._saved_multisig_address(self.wallet_name)
                if derived:
                    self.output.name_address(derived, self.wallet_name)
                    self.output.classify_address(derived, "coldkey")
                    return derived
                address = self.wallet_address(self.wallet().coldkeypub)
                self.output.name_address(address, self.wallet_name)
                self.output.classify_address(address, "coldkey")
                return address
            return None
        except typer.Exit:
            raise
        except Exception as error:
            if self.wallet_name not in wallets.list_wallets(self.wallet_path):
                # The usual cause is a name from another wallet dir / HOME
                # (e.g. a different btcli environment) — say that instead of
                # leaking the keyfile path of a wallet that never existed.
                book = " or saved multisig" if kind == "coldkey" else ""
                self.output.error(
                    f"no wallet{book} named {self.wallet_name!r} in this environment",
                    help="`btcli wallet list` shows local wallets and saved multisigs",
                )
                raise typer.Exit(1)
            shown = (
                self.wallet_name
                if param == "coldkey_ss58"
                else f"{self.wallet_name}/{self.hotkey_name}"
            )
            self.output.error(f"cannot resolve {address_cli_name(param)} {shown!r}: {error}")
            raise typer.Exit(1)

    def _saved_multisig_address(self, name: Optional[str]) -> Optional[str]:
        """Derived ss58 for a saved multisig ``name``, or None when not in the book.

        The derivation runs offline from the resolved signer set and threshold
        (the same account-id derivation the chain uses), so read paths can
        treat a multisig book name like a wallet without a connection.
        """
        if not name or cfg.get_multisig(name) is None:
            return None
        if name in self._resolving_multisigs:
            self.output.error(
                f"multisig {name!r} refers to itself through its signatories",
                help=f"fix the signer set with `btcli multisig add {name} --overwrite`",
            )
            raise typer.Exit(2)
        self._resolving_multisigs.add(name)
        try:
            return ms_helpers.derive_saved_multisig_address(self, name)
        except ValueError as error:
            self.output.error(f"cannot resolve multisig {name!r}: {error}")
            raise typer.Exit(2)
        finally:
            self._resolving_multisigs.discard(name)

    def resolve_signatory_list(self, raw: str) -> list[str]:
        """Resolve signatory refs (ss58, address-book name, wallet).

        ``raw`` may be comma-separated, space-separated, or mixed
        (``a,b``, ``a, b``, ``a b``).
        """
        parts = ms_helpers.split_signatory_refs(raw)
        if not parts:
            raise ValueError("need at least one signatory")
        return ms_helpers.resolve_native_signatories(self, parts)

    def _register_local_names(self, wallet) -> None:
        """Teach the renderer the local names for addresses it may print: the
        signing wallet's keys and every address-book contact."""
        try:
            self.output.name_address(wallet.coldkeypub.ss58_address, self.wallet_name)
            self.output.classify_address(wallet.coldkeypub.ss58_address, "coldkey")
        except Exception:
            pass  # coldkey-less wallet dir; names are cosmetic
        try:
            self.output.name_address(
                wallet.hotkey.ss58_address, f"{self.wallet_name}/{self.hotkey_name}"
            )
            self.output.classify_address(wallet.hotkey.ss58_address, "hotkey")
        except Exception:
            pass
        for entry in cfg.load_addresses():
            self.output.name_address(entry.get("address"), entry.get("name"))
        for entry in cfg.load_proxies():
            self.output.name_address(entry.get("address"), entry.get("name"))

    def _card_value(self, key: str, value) -> str:
        """Canonical display text for one intent field on the pre-sign card."""
        if isinstance(value, str) and not value.strip():
            # Empty is meaningful (e.g. set_identity clears omitted fields),
            # so show a placeholder instead of a blank cell or a hidden row.
            return "—"
        if isinstance(value, bool):
            return "yes" if value else "no"
        if isinstance(value, Balance):
            return str(value)
        if "netuid" in key and isinstance(value, int):
            name = self.output.subnet_names.get(value)
            return f"{value} ({name})" if name else str(value)
        if key.endswith("tolerance") and isinstance(value, float):
            return f"{value:.2%}"
        if isinstance(value, (list, dict)):
            text = json.dumps(value, default=str)
            return text if len(text) <= 160 else text[:159] + "…"
        return str(value)

    def review_account(self) -> Optional[str]:
        """ss58 for a review-card wallet row: saved multisig, then local coldkey."""
        if self.multisig_wallet_name:
            derived = self._saved_multisig_address(self.multisig_wallet_name)
            if derived:
                return derived
        name = self.wallet_name
        if not name:
            return None
        derived = self._saved_multisig_address(name)
        if derived:
            return derived
        try:
            return self.wallet().coldkeypub.ss58_address
        except Exception:
            return name

    def _signer_display(self, intent, wallet) -> str:
        """The account that actually signs, for review rows."""
        if self.uses_external_signer():
            return self.external_signer_address() or f"{self.signer_backend} signer"
        try:
            return public_view(wallet, intent.signer).ss58_address
        except Exception:
            return self.review_account() or self.wallet_name

    def _multisig_route(self, intent) -> Optional[tuple[str, Optional[int], int]]:
        """(name, threshold, member count) when routing via a saved multisig."""
        if not self.multisig_wallet_name:
            return None
        threshold = getattr(intent, "threshold", None)
        members = len(getattr(intent, "other_signatories", ())) + 1
        return self.multisig_wallet_name, threshold, members

    def _confirm_facts(
        self,
        intent,
        *,
        proxy_for: Optional[str],
        shield: bool,
        proxied_carrier: bool = False,
    ) -> list:
        """Routing facts shown under the final confirmation question."""
        facts: list[tuple[str, str]] = []
        route = self._multisig_route(intent)
        if route:
            name, threshold, members = route
            facts.append(("via", f"{name} · {threshold}-of-{members}" if threshold else name))
        if self.uses_external_signer():
            member = self.external_signer_address() or ""
            backend = str(self.signer_backend)
            facts.append(("signing as", f"{member} via {backend}" if member else backend))
        else:
            facts.append(("signing as", self.wallet_name))
        if proxy_for:
            facts.append(("proxy for", proxy_for))
        facts.append(("mev shield", "on" if shield else "off — no protection"))
        if shield and proxied_carrier:
            facts.append(("shield carrier", f"via proxy for {proxy_for}"))
        return facts

    def _transaction_card(
        self,
        intent,
        semantic,
        wallet,
        *,
        proxy_for: Optional[str],
        shield: bool,
        extra_rows: list[tuple],
        sections: Optional[list[tuple[str, list[tuple]]]] = None,
        fee_facts: Optional[list[tuple[str, str]]] = None,
        facts_title: str = "Fees",
        estimated_fee=None,
        shield_note: Optional[str] = None,
        note: Optional[str] = None,
    ) -> None:
        """Print the canonical pre-sign review: titled stages of aligned rows.

        Every mutation renders the same universal stage schema:
        any command-provided context stage first (e.g. "Claim", "Allocate"),
        then the preflight's structured facts ("Quote" for simulated swap
        outcomes), then "Fees", "Signer" (who signs, and the multisig /
        proxy / MEV-shield routing), and "Transaction" last with the
        semantic intent's raw fields — so what is about to be signed is
        reviewable at a glance instead of parsed out of prose. Intents with
        their own fee model (root claim, registration) supply the whole
        "Fees" stage via ``fee_facts``; everything else gets the universal
        ``estimated_fee`` row priced from the composed call. Fees is always
        present, even when the estimate is unavailable. The post-submit
        counterpart is ``Output.result_fields`` (the "Result" stage).
        """
        stages: list[tuple[str, list[tuple]]] = list(sections or [])
        if fee_facts and facts_title != "Fees":
            stages.append((facts_title, list(fee_facts)))
            fee_facts = []
        if fee_facts:
            stages.append(("Fees", list(fee_facts)))
        elif estimated_fee is not None:
            stages.append(("Fees", [("estimated fee", f"~{estimated_fee}")]))
        else:
            stages.append(("Fees", [("estimated fee", "unavailable")]))

        signer_rows: list[tuple] = []
        if self.uses_external_signer():
            member = self.external_signer_address() or f"{self.signer_backend} signer"
            signer_rows.append(("signer", f"{member} via {self.signer_backend}"))
        else:
            signer_rows.append(("signer", self._signer_display(intent, wallet)))
        route = self._multisig_route(intent)
        if route:
            name, threshold, members = route
            account = name
            derived = self._saved_multisig_address(name)
            if derived:
                account = f"{name} ({derived})"
            signer_rows.append(("multisig", account))
            if threshold == 1:
                signer_rows.append(("threshold", f"1 of {members} — executes immediately"))
            elif threshold:
                signer_rows.append(("threshold", f"{threshold} of {members}"))
        if proxy_for:
            signer_rows.append(("proxy for", proxy_for))
        if shield:
            signer_rows.append(("mev shield", "on — encrypted in the mempool until executed"))
        else:
            state = "off — no protection (call is visible in the mempool)"
            if shield_note:
                state = f"off — no protection: {shield_note}"
            signer_rows.append(("mev shield", state))
        stages.append(("Signer", signer_rows))

        tx_rows: list[tuple] = [("operation", semantic.op)]
        tx_rows.extend(extra_rows)
        children = getattr(semantic, "_children", None)
        if children:
            # A batch's own fields are just the child specs as JSON; one row
            # per child summary reads better than the raw list.
            for index, child in enumerate(children, start=1):
                tx_rows.append((f"call {index}", child.summary()))
        else:
            for spec in dataclass_fields(semantic):
                value = getattr(semantic, spec.name, None)
                if value is None:
                    continue
                label = spec.name.removesuffix("_ss58").replace("_", " ")
                if value and isinstance(value, list) and all(isinstance(i, dict) for i in value):
                    tx_rows += record_rows(label, value, self._card_value)
                else:
                    tx_rows.append((label, self._card_value(spec.name, value)))
        if note:
            tx_rows.append(("note", note, "dim"))
        stages.append(("Transaction", tx_rows))
        self.output.transaction_card(stages)

    def show_review(
        self,
        stages: list[tuple[str, list[tuple]]],
        *,
        question: str,
        confirm_facts: Optional[list[tuple[str, str]]] = None,
    ) -> None:
        """Print the universal review card and ask to sign.

        Used by paths that do not go through ``submit`` (raw ``btcli call``,
        EVM, upgrade). ``submit`` builds the same stages via ``_transaction_card``.
        """
        self.output.transaction_card(stages)
        prompt = question if question.endswith("?") else f"{question}?"
        if self.assume_yes or self.output.quiet or self.output.json_mode:
            self.confirm(prompt)
            return
        self.output.confirm_block(prompt, confirm_facts)
        self.confirm("sign and submit?", indent=4)

    def submit(
        self,
        intent,
        *,
        proxy_for: Optional[str] = None,
        force_proxy_type: Optional[str] = None,
        summary: Optional[str] = None,
        summary_note: Optional[str] = None,
        card_sections: Optional[list[tuple[str, list[tuple]]]] = None,
        wait_for_finalization: bool = False,
        before_submit: Optional[Callable[[], None]] = None,
        validate_signer: Optional[Callable[[Any], None]] = None,
        on_result: Optional[Callable[[ExtrinsicResult], None]] = None,
    ) -> Optional[ExtrinsicResult]:
        """Run a mutation with a uniform dry-run / confirm / execute / render flow.

        ``--dry-run`` shows the plan (fee, effects, warnings, policy) and stops.
        Otherwise the intent's own summary is the confirmation prompt; the intent
        is then executed, its result rendered, and the ``ExtrinsicResult``
        returned (None when the dry-run path stopped early). The prompt/summary
        comes from the intent; a command that holds richer display context than
        the intent's fields (e.g. the fund name and beta rate behind a root
        allocation) may pass ``summary`` to replace that one line,
        ``card_sections`` for the context stage (e.g. "Claim" / "Allocate"),
        and ``summary_note`` for a dim note row in Transaction when there is
        no context stage. All display context that describes the semantic
        call — ``summary_note``, ``card_sections``, and the summary as the
        confirm-block question — survives a multisig rewrite; only the
        one-line receipt summary is replaced, since the signed extrinsic is
        then a multisig round, not the call itself.

        ``proxy_for`` dispatches the call as that account via ``Proxy.proxy``,
        signed by the local wallet key (which must be its registered proxy).
        When omitted, the ``--proxy-for`` tx-global (if set) then the persistent
        ``proxy_for`` config value is used; the sentinel ``self`` bypasses that
        default and signs directly.

        Sequential workflows may request finalization and use ``before_submit``
        to persist a recovery record after confirmation, before execution, and
        ``validate_signer`` to verify the resolved signer handle right before
        ``before_submit`` and submission. ``on_result`` receives the receipt
        before rendering can exit on failure. None of these callbacks run
        during a dry-run.

        Stake-trading intents and account registrations are submitted
        MEV-shielded via ``client.submit_shielded`` unless the user opts out
        with ``--no-mev-shield`` or ``btcli config set mev_shield false``;
        ``--mev-shield`` (or config true) opts any mutation in. Shield wraps
        the already-composed call (including proxy / saved-multisig), so
        every signer backend uses the same wrap order.
        """
        # Inline import: prompt.py imports AppContext from this module, so a
        # top-level import here would be circular.
        from .prompt import confirm_wallet, replay_command

        # Routing depends on the wallet selected here. In particular, a prompt
        # can replace an unprotected default with a protected or saved multisig
        # wallet. Public wallet confirmation does not unlock signing keys.
        confirm_wallet(
            self,
            help_text=(
                "Wallet containing the signing hotkey."
                if intent.signer == "hotkey"
                else "Wallet whose coldkey signs this transaction."
            ),
            require_coldkey=intent.signer == "coldkey",
        )
        protected_preview_origin = None
        if force_proxy_type is None:
            force_proxy_type = self.force_proxy_type
        if force_proxy_type is not None:
            force_proxy_type = str(getattr(force_proxy_type, "value", force_proxy_type))
        # Track whether the caller / --proxy-for flag chose a dispatch target
        # before falling back to config, so protected-account auto-announce
        # does not override an explicit choice (including the `self` sentinel).
        user_set_proxy = (
            proxy_for is not None or self.proxy_for is not None or cfg.get("proxy_for") == "self"
        )
        requested_proxy = self.proxy_for if proxy_for is None else proxy_for
        proxy_for = self.resolve_dispatch_proxy(proxy_for)
        if not user_set_proxy and proxy_for is None:
            # Inline import: cli.protected imports AppContext from this module.
            from .. import protected_account as pa
            from .protected import (
                PROTECTED_BYPASS_OPS,
                _get_protected_record,
                _refresh_live_allows,
                maybe_route_protected,
            )

            if self.dry_run:
                # Preview instant allows against the protected origin. Delayed
                # calls only print what would be announced — never Proxy.proxy
                # wrap them (delay > 0 would fail as Unannounced).
                record = (
                    _get_protected_record(self, require_ready=True)
                    if self.wallet_name
                    and intent.signer != "hotkey"
                    and intent.op not in PROTECTED_BYPASS_OPS
                    else None
                )
                if record is not None:
                    record = _refresh_live_allows(self, record)
                    dispatcher = record.get("controller_ss58")
                    instant = pa.instant_proxy_type_for(
                        intent.op, record, dispatcher_ss58=dispatcher, intent=intent
                    )
                    if instant is not None:
                        proxy_for = record["protected_ss58"]
                        if force_proxy_type is None:
                            force_proxy_type = instant
                    else:
                        protected_preview_origin = record["protected_ss58"]
                        self.output.message(
                            f"[dim]protected account {record.get('name')} "
                            f"({record['protected_ss58']}): this call would be "
                            f"announced (delay {record.get('delay_blocks')} blocks), "
                            "not executed immediately[/dim]"
                        )
            else:
                proxy_for, instant_type, announced = maybe_route_protected(
                    self, intent, proxy_for=proxy_for, user_set_proxy=user_set_proxy
                )
                if announced:
                    return None
                if instant_type is not None and force_proxy_type is None:
                    force_proxy_type = instant_type
        if force_proxy_type is not None and proxy_for is None:
            self.output.error(
                "--force-proxy-type requires --proxy-for",
                help="pass --proxy-for <account>, or drop --force-proxy-type",
            )
            raise typer.Exit(2)
        proxied_carrier = self.proxied_carrier
        if proxied_carrier and proxy_for is None:
            self.output.error(
                "--proxied-carrier requires --proxy-for",
                help="pass --proxy-for <account>, or drop --proxied-carrier",
            )
            raise typer.Exit(2)

        if needs_explicit_burn_limit(intent) and (
            intent.op != "burned_register" or cfg.get_multisig(self.wallet_name) is not None
        ):
            self.output.error(
                "this burned registration requires an explicit maximum cost",
                help="use --max-burn with subnets register, --max-burn-tao with "
                "tx burned-register, or max_burn_tao in the inner call; all co-signers "
                "must use the same amount",
            )
            raise typer.Exit(2)

        burned_registration_split = None
        if isinstance(intent, BurnedRegister) and (not self.dry_run or intent.max_burn_tao is None):
            burned_registration_split = self.run(
                lambda client: neuron_registration_split(client._substrate, intent.netuid)
            )
            burn, lock = burned_registration_split
            intent = intent.pin_limit(burn + lock)

        rounds_plan = self._plan_signatory_rounds(intent)
        if proxied_carrier and (
            rounds_plan is not None or getattr(intent, "op", None) in ms_helpers._MULTISIG_OPS
        ):
            self._refuse_multisig_proxied_carrier()
        if rounds_plan is not None:
            # Each round re-enters submit; the command's display context
            # (summary, note, context stage) must survive into every round's
            # review card, not just a direct single-wrap submission.
            return self._submit_signatory_rounds(
                intent,
                rounds_plan,
                proxy_for=proxy_for,
                force_proxy_type=force_proxy_type,
                summary=summary,
                summary_note=summary_note,
                card_sections=card_sections,
                wait_for_finalization=wait_for_finalization,
                before_submit=before_submit,
                validate_signer=validate_signer,
                on_result=on_result,
            )

        # ``-w <multisig>``: rewrite the intent as a multisig approval signed
        # by a member. Must run before wallet() because the
        # multisig name is not a coldkey directory.
        unwrapped_intent = intent
        # Announced execution selects a validated multisig member solely to pay
        # fees. It deliberately has no multisig dispatch adapter or review-card
        # route, but its explicit --signatory is still a valid selection.
        announcement_fee_payer = (
            intent.op in ms_helpers._PROXY_ANNOUNCEMENT_FEE_PAYER_OPS
            and cfg.get_multisig(self.wallet_name) is not None
        )
        try:
            intent = ms_helpers.wrap_intent_for_multisig_wallet(self, intent)
        except ValueError as error:
            self.output.error(str(error))
            raise typer.Exit(2) from error
        semantic_question = None
        if intent is not unwrapped_intent:
            # The signature now approves a multisig round, so the caller's
            # one-line summary no longer names what gets signed. It still
            # describes the semantic call, so keep it as the confirm-block
            # question, where the routing facts spell out the multisig layer.
            # The note (like card_sections) also describes the semantic call
            # and survives the rewrite.
            semantic_question = summary or unwrapped_intent.summary()
            summary = None
            if proxied_carrier:
                self._refuse_multisig_proxied_carrier()
        if (
            self.signatory_wallet
            and self.multisig_wallet_name is None
            and not announcement_fee_payer
        ):
            # A typo'd or missing multisig name must not degrade into a plain
            # single-signer transaction: the user explicitly asked for a
            # multisig member to sign.
            self.output.error(
                f"--signatory given, but -w {self.wallet_name!r} is not in this "
                "environment's multisig book (`btcli multisig list`)",
                help="pass -w <saved-multisig-name>, or drop --signatory to sign "
                f"directly as {self.wallet_name!r}",
            )
            raise typer.Exit(2)
        semantic_intent = intent.semantic_intent()
        shield, shield_forced = self.resolve_mev_shield(
            default=semantic_intent.mev_shield_default,
            required=semantic_intent.mev_shield_required,
            op=semantic_intent.op,
        )
        # Why the shield is off when it normally would be on; rendered with
        # the card's "mev shield  off" row instead of as floating prose.
        shield_note: Optional[str] = None

        wallet = self.wallet()
        self._register_local_names(wallet)
        options = {"proxy_for": proxy_for, "proxy_type": force_proxy_type}
        if proxied_carrier:
            options["proxied_carrier"] = True
        approved_registration_quotes: set[tuple[str, str, int]] = set()

        def approve_registration(quote):
            identity = (quote.recipient_account, quote.payer_account, quote.deposit.rao)
            if identity not in approved_registration_quotes:
                confirm_registration_sponsorship(self, quote)
                approved_registration_quotes.add(identity)
            return True

        sponsorship_options = {
            "max_registration_deposit": self.max_registration_deposit,
        }

        async def approve_registration_during_execution(quote):
            identity = (quote.recipient_account, quote.payer_account, quote.deposit.rao)
            if identity in approved_registration_quotes:
                return True
            if (
                self.max_registration_deposit is not None
                or self.output.json_mode
                or not sys.stdin.isatty()
            ):
                return approve_registration(quote)
            # A changed quote or an external signer may need approval here.
            # Keep RPC heartbeats alive while the user considers the deposit.
            return await asyncio.to_thread(approve_registration, quote)

        sponsorship_options["on_registration_sponsorship"] = approve_registration_during_execution
        registration_quote = None
        registration_flow = None
        neuron_reg_cost = None
        neuron_reg_lines: list[str] = []
        intent_summary = intent.summary()
        base_summary = summary or intent_summary
        summary = base_summary
        if intent.op == "register_subnet":

            async def _registration_preview(client):
                block = await client.block()
                quote_rao = await client.runtime(
                    runtime_apis.SubnetRegistrationRuntimeApi.get_network_registration_cost,
                    [],
                    block=block,
                )
                quote = client.balance(int(quote_rao))
                if self.assume_yes:
                    return quote, None
                networks, subnet_limit, cleanup_queue, registration_queue = await asyncio.gather(
                    client.query_map(storage.SubtensorModule.NetworksAdded, block=block),
                    client.query(storage.SubtensorModule.SubnetLimit, block=block),
                    client.query(storage.SubtensorModule.DissolveCleanupQueue, block=block),
                    client.query(storage.SubtensorModule.NetworkRegistrationQueue, block=block),
                )
                active = sum(1 for netuid, added in networks if int(netuid) != 0 and bool(added))
                cleanup_queue = list(cleanup_queue or [])
                registration_queue = list(registration_queue or [])
                if active + len(cleanup_queue) < int(subnet_limit):
                    return quote, "immediate · no deregistration needed"
                if len(cleanup_queue) > len(registration_queue):
                    target = int(cleanup_queue[0]) if cleanup_queue else None
                    flow = "queued · waits for deregistration cleanup"
                    if target is not None:
                        flow += f" of subnet {target}"
                    return quote, flow
                prune = await client.runtime(
                    runtime_apis.SubnetInfoRuntimeApi.get_subnet_to_prune,
                    [],
                    block=block,
                )
                if prune is None:
                    return quote, "blocked · no subnet is eligible for deregistration"
                return quote, f"queued · deregisters subnet {int(prune)} before registration"

            registration_quote, registration_flow = self.run(_registration_preview)
            summary += f" for {registration_quote.decimal:,.9f} TAO"
        elif not self.dry_run and semantic_intent.op in ("burned_register", "root_register"):
            netuid = 0 if semantic_intent.op == "root_register" else semantic_intent.netuid

            async def _neuron_reg_preview(client):
                return await neuron_registration_split(client._substrate, netuid)

            burn, lock = burned_registration_split or self.run(_neuron_reg_preview)
            summary += f" — {_registration_split_suffix(burn, lock)}"
            recycled = semantic_intent.op == "root_register"
            neuron_reg_cost = f"{burn} {'recycled' if recycled else 'burned'}"
            if lock.rao:
                neuron_reg_cost += f" + {lock} locked as collateral"
            if lock.rao:
                lock_line = f"lock {lock} as miner collateral"
            elif recycled:
                lock_line = "lock none"
            else:
                lock_line = "lock none (full cost is burned)"
            neuron_reg_lines = [
                f"burn {burn} ({'recycled into issuance' if recycled else 'destroyed'})",
                lock_line,
            ]
        summary += f" [as {proxy_for} via proxy]" if proxy_for else ""
        # Privileged intents say up front which key the chain will accept, so
        # nobody signs (or approves a multisig) before learning the call needs
        # a different origin.
        if semantic_intent.origin == "root":
            self.output.message("[dim]requires: chain sudo key (call wrapped in Sudo.sudo)[/dim]")
        elif semantic_intent.origin == "subnet_owner":
            self.output.message("[dim]requires: subnet owner coldkey[/dim]")

        if self.uses_extension_signer():
            self.reset_extension_session()
        if self.uses_vault_signer():
            # Display-only context for the vault page ("what am I signing?").
            self.vault_signer().summary = summary

        async def _plan(client):
            signer = await self.resolve_signing_wallet(intent.signer)
            plan_target = signer if self.uses_external_signer() else wallet
            preview_intent = (
                _ProtectedPreviewIntent(intent, protected_preview_origin)
                if protected_preview_origin is not None
                else intent
            )
            try:
                return await client.plan(preview_intent, plan_target, shielded=shield, **options)
            finally:
                if self.uses_extension_signer() and hasattr(signer, "close"):
                    await signer.close()

        if self.dry_run:
            plan = self.run(_plan)
            from ..shielding import contains_account_registration

            async def _registration_default(client):
                return await contains_account_registration(client._substrate, plan.call)

            shield, shield_forced = self.resolve_mev_shield(
                default=semantic_intent.mev_shield_default or self.run(_registration_default),
                required=semantic_intent.mev_shield_required,
                op=semantic_intent.op,
            )
            if shield != plan.shielded:
                plan = self.run(_plan)
            if protected_preview_origin is not None:
                plan.effects.append(
                    f"previewed as protected account {protected_preview_origin}; "
                    "announcement required before execution"
                )
            if base_summary != intent_summary:
                plan.summary = base_summary
                plan.effects = [
                    base_summary if effect == intent_summary else effect for effect in plan.effects
                ]
            if summary_note:
                plan.effects.append(summary_note)
            if shield:
                plan.effects.append(
                    "submitted MEV-shielded: the call stays encrypted in the "
                    "mempool until the block author decrypts and executes it"
                )

                async def _shield_fee_warning(client):
                    return await self._shield_outer_fee_shortfall(
                        client,
                        plan.signer_address,
                        call=plan.call,
                        intent=intent,
                        wallet=wallet,
                        proxy_for=proxy_for,
                        proxy_type=force_proxy_type,
                        account_registration=await contains_account_registration(
                            client._substrate, plan.call
                        ),
                        proxied_carrier=proxied_carrier,
                    )

                shortfall = self.run(_shield_fee_warning)
                if shortfall is not None:
                    plan.warnings.append(shortfall)
            self.output.plan(plan, command=replay_command())
            if not plan.ok:
                raise typer.Exit(1)
            return None

        # Surface intent warnings before the user confirms (dry-run already
        # prints them via ``output.plan``). Root-claim also computes the fee
        # preview and refuses when free TAO cannot cover the reserved
        # inclusion fee. Pick an external signer's public account here too so
        # registration and shielding are shown before the transaction review.
        fee_facts: list[tuple[str, str]] = []
        facts_title = "Fees"
        estimated_fee = None
        sponsorship_quote = None
        preview_wallet = None

        async def _preflight(client):
            nonlocal preview_wallet
            preview_wallet = (
                await self.resolve_signing_wallet(intent.signer, pick_account=True)
                if self.uses_external_signer()
                else wallet
            )
            try:
                preview = await client.preflight(
                    intent,
                    preview_wallet,
                    proxy_for=proxy_for,
                    proxy_type=force_proxy_type,
                    shielded=False,
                )
            except Exception as error:
                # A lending quote the chain refuses is the error the call would
                # fail with: stop before the review and the signature, and print
                # it as the guided lending error rather than a preflight warning.
                if isinstance(error, ChainError) and _is_lending_intent(semantic_intent):
                    raise
                # Optional fee previews may fail, but an unknown recipient
                # setup cost must not fall through to unlocking a wallet.
                from ..hashed import has_receiving_setup_inputs

                if await has_receiving_setup_inputs(client._substrate, preview_wallet, intent):
                    raise
                return (
                    [],
                    [f"preflight checks could not complete: {error}"],
                    [],
                    [],
                    "Fees",
                    None,
                    None,
                    False,
                )
            finally:
                if self.uses_extension_signer() and hasattr(preview_wallet, "close"):
                    await preview_wallet.close()
            if preview.chain_error is not None and _is_lending_intent(semantic_intent):
                # The chain refused the lending quote: print that error, before
                # the review and the signature.
                raise preview.chain_error
            warnings = list(preview.warnings)
            if semantic_intent.op in ("claim_root", "claim_root_with_hotkey"):
                effects = list(preview.effects)
            else:
                effects = []
            return (
                effects,
                warnings,
                list(preview.blocks),
                list(preview.facts),
                preview.facts_title,
                preview.estimated_fee,
                getattr(preview, "registration_sponsorship", None),
                preview.account_registration,
            )

        (
            effects,
            warnings,
            blocks,
            fee_facts,
            facts_title,
            estimated_fee,
            sponsorship_quote,
            account_registration,
        ) = self.run(_preflight)
        shield, shield_forced = self.resolve_mev_shield(
            default=semantic_intent.mev_shield_default or account_registration,
            required=semantic_intent.mev_shield_required,
            op=semantic_intent.op,
        )
        summary_line = intent.summary()
        # Structured facts render as the review card's "Fees" stage; the
        # prose effect lines only print where the card cannot (quiet/json
        # sessions, or intents with no structured preview).
        if fee_facts and not (self.output.quiet or self.output.json_mode):
            effects = []
        for effect in effects:
            if effect == summary_line:
                continue
            rendered = escape(self.output.with_subnets(self.output.with_names(effect)))
            self.output.message(f"[dim]{rendered}[/dim]")
        for warning in warnings:
            rendered = escape(self.output.with_subnets(self.output.with_names(warning)))
            self.output.message(f"[{STYLE_WARNING}]warning:[/{STYLE_WARNING}] {rendered}")
        if blocks:
            for block in blocks:
                self.output.error(
                    block,
                    help="resolve this hard stop before submitting",
                )
            raise typer.Exit(1)

        # Outer MevShield.submit_encrypted has no netuid, so fees_in_alpha cannot
        # route — free TAO must cover the carrier. Bare remove_stake (etc.) can
        # pay in alpha; downgrade the stake default before confirm so the summary
        # is honest and α-only coldkeys still unstake. External signers resolve
        # the fee payer later; _execute repeats this check for them.
        if shield and not self.uses_external_signer():
            try:
                fee_payer = public_view(wallet, intent.signer).ss58_address
            except Exception:
                fee_payer = None
            if fee_payer is not None:

                async def _shield_fee_preflight(client):
                    return await self._shield_outer_fee_shortfall(
                        client,
                        fee_payer,
                        intent=intent,
                        wallet=wallet,
                        proxy_for=proxy_for,
                        proxy_type=force_proxy_type,
                        account_registration=account_registration,
                        proxied_carrier=proxied_carrier,
                    )

                shortfall = self.run(_shield_fee_preflight)
                if shortfall is not None:
                    alpha_eligible = _can_pay_fee_in_alpha(intent, proxy_for, account_registration)
                    if shield_forced or semantic_intent.mev_shield_required or not alpha_eligible:
                        self.output.error(
                            shortfall,
                            help=self._shield_shortfall_help(
                                shortfall,
                                semantic_op=semantic_intent.op,
                                mev_shield_required=semantic_intent.mev_shield_required,
                                alpha_eligible=alpha_eligible,
                                proxy_for=proxy_for,
                            ),
                        )
                        raise typer.Exit(2)
                    shield = False
                    shield_note = (
                        "free TAO cannot cover the outer carrier fee "
                        "(alpha fees only work on the unshielded call)"
                    )

        if shield:

            async def _shielded_preview(client):
                # Reuse the selected public account. Reopening an extension
                # here can change the approval identity or prompt twice.
                return await client.preflight(
                    intent,
                    preview_wallet,
                    proxy_for=proxy_for,
                    proxy_type=force_proxy_type,
                    shielded=True,
                    proxied_carrier=proxied_carrier,
                )

            shield_preview = self.run(_shielded_preview)
            estimated_fee = shield_preview.estimated_fee
            fee_facts = list(shield_preview.facts)
            for block in shield_preview.blocks:
                self.output.error(block, help="resolve this hard stop before submitting")
            if shield_preview.blocks:
                raise typer.Exit(1)
            summary += " [MEV-shielded]"
        if self.uses_vault_signer():
            self.vault_signer().summary = summary

        def _print_registration_notes() -> None:
            if self.assume_yes:
                return
            if registration_flow is not None:
                self.output.message(f"[dim]{registration_flow}[/dim]")
            for line in neuron_reg_lines:
                self.output.message(f"[dim]{line}[/dim]")

        # Every mutation gets a context stage: command-provided rows, or a
        # default built from the semantic summary so transfer / stake / …
        # use the same Claim / Allocate skeleton.
        if card_sections is None:
            context_rows: list[tuple] = []
            owner = self.review_account()
            if owner:
                context_rows.append(("wallet", owner))
            context_rows.append(("summary", semantic_question or semantic_intent.summary()))
            if summary_note:
                context_rows.append(("note", summary_note, "dim"))
            card_sections = [(_review_title(semantic_intent.op), context_rows)]

        # Registration cost is not an intent field; it lands on Transaction.
        card_extras: list[tuple] = []
        if registration_quote is not None:
            card_extras.append(("cost", str(registration_quote)))
        if neuron_reg_cost is not None:
            # Registration burn belongs on the card itself: dim prose notes
            # are skipped under --yes, and the card renders in every human
            # session.
            card_extras.append(("cost", neuron_reg_cost))
        if isinstance(semantic_intent, BurnedRegister) and semantic_intent.max_burn_tao is not None:
            card_extras.append(
                ("maximum registration cost", f"{semantic_intent.max_burn_tao.decimal:,.9f} TAO")
            )

        if self.uses_extension_signer():
            # Preflight selected the account and closed only its signer handle.
            # Reopen that selection at execution; never repick after quoting it.
            _print_registration_notes()
            # The extension popup is the approval surface: it shows this same
            # transaction and requires an explicit approve/reject there, so a
            # terminal prompt would only bounce the user between windows.
            self._transaction_card(
                intent,
                semantic_intent,
                wallet,
                proxy_for=proxy_for,
                shield=shield,
                extra_rows=card_extras,
                sections=card_sections,
                fee_facts=fee_facts,
                facts_title=facts_title,
                estimated_fee=estimated_fee,
                shield_note=shield_note,
                note=None if card_sections else summary_note,
            )
            self.output.message(
                "[dim]approve or reject the request in the wallet extension popup[/dim]"
            )
        else:
            _print_registration_notes()
            # The review card renders in every human session, including
            # --yes (it is information, not a prompt); quiet/json suppress
            # it inside transaction_card.
            self._transaction_card(
                intent,
                semantic_intent,
                wallet,
                proxy_for=proxy_for,
                shield=shield,
                extra_rows=card_extras,
                sections=card_sections,
                fee_facts=fee_facts,
                facts_title=facts_title,
                estimated_fee=estimated_fee,
                shield_note=shield_note,
                note=None if card_sections else summary_note,
            )
            if self.assume_yes or self.output.quiet or self.output.json_mode:
                # --yes skips the prompt; quiet/json sessions keep the
                # one-line prompt (which errors without --yes).
                self.confirm(f"{summary}?")
            else:
                # Behind a multisig rewrite the adapter summary front-loads the
                # dispatch mechanics; the question should name the semantic
                # action while the facts below carry the routing.
                question = summary
                if self._multisig_route(intent):
                    question = self.output.with_names(
                        semantic_question or semantic_intent.summary()
                    )
                self.output.confirm_block(
                    f"{question}?",
                    self._confirm_facts(
                        intent,
                        proxy_for=proxy_for,
                        shield=shield,
                        proxied_carrier=proxied_carrier,
                    ),
                )
                self.confirm("sign and submit?", indent=4)

        if sponsorship_quote is not None:
            approve_registration(sponsorship_quote)

        # Native keyfiles unlock synchronously on their first signature. Unlock
        # encrypted coldkeys eagerly instead: a wrong password can be retried
        # on the spot (instead of aborting and losing every prompt answer).
        # The live spinner pauses for prompts; unlocking here still keeps the
        # password on a clean line before submit starts.
        local_signer = None
        if (
            intent.signer == "coldkey"
            and not self.uses_external_signer()
            and (intent.op == "register_subnet" or _coldkey_encrypted(wallet))
        ):
            signing_key = self._unlock_coldkey(wallet)
            try:
                hotkey = wallet.hotkeypub
            except FileNotFoundError:
                try:
                    hotkey = wallet.hotkey
                except Exception:
                    hotkey = None  # coldkey-only wallet; intents needing it fail on use
            # Keep the wallet shape because intents may default their hotkey
            # from it, while replacing the signing side with the keypair that
            # was already unlocked above. Retain the directory context too:
            # submission must rediscover the same recipient setup as preflight.
            local_signer = SimpleNamespace(
                _wallet=wallet,
                coldkey=signing_key,
                coldkeypub=wallet.coldkeypub,
                hotkey=hotkey,
            )
        elif intent.signer == "hotkey" and not self.uses_external_signer():
            from ..pq_migration import PqMigrationSigner, is_pq_wallet

            if is_pq_wallet(wallet, "hotkey"):
                hotkey_pair = PqMigrationSigner(
                    wallet,
                    role="hotkey",
                    password_file=self.wallet_password_file,
                    macos_prompt=self.macos_password,
                    keychain=self.keychain_password,
                )
                hotkey_pair._unlock()
                try:
                    coldkeypub = wallet.coldkeypub
                except FileNotFoundError:
                    coldkeypub = None
                local_signer = SimpleNamespace(
                    _wallet=wallet,
                    coldkey=None,
                    coldkeypub=coldkeypub,
                    hotkey=hotkey_pair,
                    hotkeypub=wallet.hotkeypub,
                )
            elif not (
                self.macos_password or self.keychain_password or self.wallet_password_file
            ) and _hotkey_encrypted(wallet):
                # Same hazard for encrypted hotkeys: the lazy unlock at first
                # signature would prompt underneath the submission spinner. Unlock
                # now, while the terminal still belongs to prompts.
                hotkey_pair = wallet.get_hotkey()
                try:
                    coldkeypub = wallet.coldkeypub
                except FileNotFoundError:
                    coldkeypub = None  # hotkey-only wallet; intents needing it fail on use
                local_signer = SimpleNamespace(
                    _wallet=wallet,
                    coldkey=None,
                    coldkeypub=coldkeypub,
                    hotkey=hotkey_pair,
                )

        def activity_update(_text: str, _announce: bool = False) -> None:
            pass

        def _registration_progress(progress: dict) -> None:
            stage = progress.get("stage")
            cleanup = progress.get("deregistered_netuid") or progress.get("cleanup_netuid")
            if stage == "queued":
                if progress.get("deregistered_netuid") is not None:
                    text = f"capacity is full · deregistering subnet {cleanup} before registration"
                elif cleanup is not None:
                    text = f"registration queued · waiting for subnet {cleanup} cleanup"
                else:
                    text = "registration queued · waiting for deregistration cleanup"
                activity_update(text, True)
            elif stage == "waiting":
                subject = f"subnet {cleanup} cleanup" if cleanup is not None else "cleanup"
                elapsed = int(progress.get("blocks_since_call", 0))
                unit = "block" if elapsed == 1 else "blocks"
                activity_update(
                    f"{subject} · {elapsed} {unit} since call · waiting for NetworkAdded",
                    False,
                )
            elif stage == "registered":
                activity_update(
                    f"NetworkAdded · subnet {progress.get('netuid')} · "
                    f"block {progress.get('block')}",
                    False,
                )

        use_shield = shield
        signed_with = None

        async def _execute(client):
            nonlocal use_shield, signed_with
            if use_shield and await client.read("mev_shield_next_key") is None:
                # The MevShield pallet isn't active here (e.g. localnet). A
                # forced / required shield must fail loudly; the built-in
                # default degrades visibly so the command still works.
                if shield_forced or semantic_intent.mev_shield_required:
                    raise BittensorError(
                        "MEV shield is not active on this network "
                        "(MevShield.NextKey is unset); "
                        + (
                            f"{semantic_intent.op} cannot submit unshielded"
                            if semantic_intent.mev_shield_required
                            else "pass --no-mev-shield to submit unshielded"
                        )
                    )
                await ensure_shield_fallback_allowed(client._substrate)
                self.output.message(
                    "[dim]MEV shield is not active on this network — submitting unshielded[/dim]"
                )
                use_shield = False
            signer = signed_with = local_signer or await self.resolve_signing_wallet(intent.signer)
            # Registered accounts sign only from finalized authority. Return a
            # finalized receipt so the next ordinary CLI command can safely use
            # the next rotating key generation.
            finalize = wait_for_finalization or (
                not self.uses_external_signer()
                and wallets.requires_registration(resolve_signer(signer, intent.signer))
            )
            if use_shield and self.uses_external_signer():
                # Local wallets already preflighted before confirm; external
                # signers only know the fee payer after account pick.
                try:
                    fee_payer = public_view(signer, intent.signer).ss58_address
                except Exception:
                    fee_payer = None
                shortfall = (
                    await self._shield_outer_fee_shortfall(
                        client,
                        fee_payer,
                        intent=intent,
                        wallet=signer,
                        account_registration=account_registration,
                        **options,
                    )
                    if fee_payer is not None
                    else None
                )
                if shortfall is not None:
                    alpha_eligible = _can_pay_fee_in_alpha(
                        intent, options.get("proxy_for"), account_registration
                    )
                    if shield_forced or semantic_intent.mev_shield_required or not alpha_eligible:
                        raise BittensorError(
                            f"{shortfall}; "
                            + self._shield_shortfall_help(
                                shortfall,
                                semantic_op=semantic_intent.op,
                                mev_shield_required=semantic_intent.mev_shield_required,
                                alpha_eligible=alpha_eligible,
                                proxy_for=options.get("proxy_for"),
                            )
                        )
                    self.output.message(
                        "[dim]MEV shield skipped: free TAO cannot cover the outer "
                        "carrier fee (alpha fees only work on the unshielded call) "
                        "— submitting unshielded[/dim]"
                    )
                    use_shield = False
            if use_shield:
                await self._prepare_two_stage_signer(signer)
            result = None
            try:
                if validate_signer is not None:
                    validate_signer(signer)
                if before_submit is not None:
                    before_submit()
                if use_shield:
                    shield_options = {
                        "wait_for_finalization": finalize,
                        **options,
                        **sponsorship_options,
                    }
                    if intent.op == "register_subnet":
                        shield_options["on_progress"] = _registration_progress
                    result = await client.submit_shielded(
                        intent,
                        signer,
                        **shield_options,
                    )
                else:
                    registration_default_allowed, _ = self.resolve_mev_shield(default=True)
                    execute_options = {
                        "shielded": (
                            None
                            if registration_default_allowed and not shield_note and not shield
                            else False
                        ),
                        "wait_for_finalization": finalize,
                        **options,
                        **sponsorship_options,
                    }
                    if intent.op == "register_subnet":
                        execute_options["on_progress"] = _registration_progress
                    execution_intent = intent
                    if intent.op == "pow_register":
                        # Human confirmation and key unlock may outlive a proof.
                        # Refresh the public challenge after both, preserving the
                        # already-approved registration target and signer.
                        from ..pow_registration import MAX_WORK_AGE_BLOCKS, effective_difficulty

                        height = await client.block()
                        bounds = await asyncio.gather(
                            *(
                                client.query(item, [intent.netuid], block=height)
                                for item in (
                                    storage.SubtensorModule.Difficulty,
                                    storage.SubtensorModule.MinDifficulty,
                                    storage.SubtensorModule.MaxDifficulty,
                                )
                            )
                        )
                        target = ((1 << 256) - 1) // effective_difficulty(*bounds)
                        invalid_difficulty = (
                            int.from_bytes(
                                bytes.fromhex(intent.work_hex.removeprefix("0x")), "little"
                            )
                            > target
                        )
                        if (
                            height < intent.work_block
                            or height - intent.work_block >= MAX_WORK_AGE_BLOCKS
                            or invalid_difficulty
                        ):
                            execution_intent = await client.mine_pow_registration(
                                intent.netuid,
                                intent.hotkey_address(signer, intent.hotkey_ss58),
                                proxy_for or public_view(signer, "coldkey").ss58_address,
                                workers=intent.mining_workers,
                                max_seconds=intent.mining_timeout,
                                backend=intent.mining_backend,
                                device_ids=intent.mining_device_ids,
                            )
                    for pow_attempt in range(3 if intent.op == "pow_register" else 1):
                        result = await client.execute(
                            execution_intent,
                            signer,
                            **execute_options,
                        )
                        if (
                            intent.op != "pow_register"
                            or result.success
                            or pow_attempt == 2
                            or result.block_hash is not None
                            or result.extrinsic_id is not None
                            or result.events
                            or result.fee is not None
                            or result.error is None
                            or result.error.name not in {"InvalidWorkBlock", "BadRequest"}
                        ):
                            break
                        # Signing and RPC latency may consume the allowed proof
                        # window. Retry only a pool rejection with confirmed
                        # expiry; never replay an included or uncertain delivery.
                        # Older runtimes report an expired proof as BadRequest.
                        height = await client.block()
                        if height - execution_intent.work_block < MAX_WORK_AGE_BLOCKS:
                            break
                        self.output.message(
                            "[dim]registration proof expired before inclusion; "
                            "mining a fresh proof[/dim]"
                        )
                        execution_intent = await client.mine_pow_registration(
                            intent.netuid,
                            intent.hotkey_address(signer, intent.hotkey_ss58),
                            proxy_for or public_view(signer, "coldkey").ss58_address,
                            workers=intent.mining_workers,
                            max_seconds=intent.mining_timeout,
                            backend=intent.mining_backend,
                            device_ids=intent.mining_device_ids,
                        )
                # Shielded results carry the decrypted inner extrinsic's
                # receipt, so the co-signer followup works for both paths.
                # Skipped mid-chain: the next approval happens in this same
                # run, so co-signer instructions would only be noise.
                if not self.rounds_intermediate():
                    await self._attach_multisig_followup(client, intent, result)
                return result
            finally:
                if hasattr(signer, "report_transaction_result"):
                    with contextlib.suppress(Exception):
                        await signer.report_transaction_result(
                            bool(result is not None and result.success)
                        )
                if hasattr(signer, "close"):
                    await signer.close()

        if intent.op == "register_subnet":
            with self.output.activity("submitting subnet registration") as update:
                activity_update = update
                result = self.run(_execute)
            if (
                result.success
                and registration_quote is not None
                and "registration_price_rao" not in result.data
            ):
                result = replace(
                    result,
                    data={
                        **result.data,
                        "registration_price_rao": registration_quote.rao,
                    },
                )
        else:
            with self.output.activity("submitting transaction…"):
                result = self.run(_execute)
        if on_result is not None:
            on_result(result)
        if result.success and self.rounds_intermediate():
            # Chained run, and another approval follows immediately: a one-line
            # acknowledgment is enough. The full receipt and the co-signer
            # followup render once, after the final round.
            recorded = (
                f"recorded — extrinsic {result.extrinsic_id}" if result.extrinsic_id else "recorded"
            )
            self.output.step("approval", recorded, state="done")
            return result
        rendered = (
            self.output.registration_result(result)
            if intent.op == "register_subnet"
            else self.output.result(result, summary)
        )
        if not rendered:
            if (
                use_shield
                and result.data.get("shielded") is not True
                and result.error is not None
                and result.error.name == "Payment"
                and _can_pay_fee_in_alpha(intent, options.get("proxy_for"), account_registration)
            ):
                # The encrypted pool submission could not pay its carrier fee.
                # Outer carrier fees need free TAO; alpha fees only apply to the
                # bare call.
                self.output.message(
                    "[dim]the submission was MEV-shielded; the outer carrier needs "
                    "free TAO (alpha fees only work unshielded) — retry with "
                    "--no-mev-shield[/dim]"
                )
            if (
                use_shield
                and result.error is not None
                and result.error.name in SHIELD_TIMING_ERRORS
                and not semantic_intent.mev_shield_required
            ):
                self.output.message("[dim]retry with --no-mev-shield to submit in the clear[/dim]")
            raise typer.Exit(1)
        if intent.verify:
            # The paired read that confirms the effect actually landed.
            self.output.message(
                f"[dim]verify: `btcli query {intent.verify.replace('_', '-')} ...`[/dim]"
            )
        if result.success:
            self._maybe_offer_root_claim(
                intent,
                origin=proxy_for,
                signer=signed_with,
                proxy_for=requested_proxy,
                validate_signer=validate_signer,
            )
        return result

    def _maybe_offer_root_claim(
        self,
        intent,
        *,
        origin: Optional[str] = None,
        signer: Any = None,
        proxy_for: Optional[str] = None,
        validate_signer: Optional[Callable[[Any], None]] = None,
    ) -> None:
        """After unstaking root principal (`btcli stake remove` on netuid 0),
        offer ``btcli root claim`` if yield is still owed.

        The entitlement is read for the account the unstake dispatched as:
        ``origin`` (the proxied account) or else the ``signer`` that signed it.
        ``proxy_for`` is the caller's dispatch choice, passed on unchanged so
        the claim routes the same way as the unstake.

        ``--claim`` already redeemed the basket in the same batch. ``--yes`` and
        non-interactive sessions print the leftover-yield hint and stop — they
        do not auto-claim. A claim pays this validator's whole entitlement,
        not a slice of the unstake; the chain has no proportional-claim call.
        """
        if getattr(intent, "claim", False):
            return
        if intent.op not in ("remove_stake", "remove_stake_limit", "unstake_all"):
            return
        if intent.op != "unstake_all" and getattr(intent, "netuid", None) != 0:
            return
        hotkey = getattr(intent, "hotkey_ss58", None)
        if not hotkey:
            return

        async def _payout(client):
            try:
                owner = origin or public_view(signer, "coldkey").ss58_address
                owner = parse_recipient(owner).account
            except Exception:
                return 0
            rao = await _root_claimable_rao(client._substrate, owner, hotkey)
            return 0 if rao is None else rao

        rao = self.run(_payout)
        if rao <= 0:
            return
        amount = Balance.from_rao(rao)
        hint = (
            f"{amount} remains claimable via `btcli root claim --hotkey {hotkey}"
            f"{f' --proxy-for {proxy_for}' if proxy_for else ''}` "
            "(unstaking root principal does not claim basket yield). "
            "A claim pays this validator's whole entitlement, not a slice of the unstake."
        )
        # Inline import: prompt.py imports AppContext from this module.
        from .prompt import interactive

        if not interactive(self) or self.assume_yes:
            self.output.message(hint)
            return
        if self.output.confirm(
            f"{amount} remains claimable. Claim this validator's whole basket entitlement now?"
        ):
            self.submit(
                ClaimRootWithHotkey(hotkey_ss58=hotkey),
                proxy_for=proxy_for,
                validate_signer=validate_signer,
            )
        else:
            self.output.message(hint)

    def _refuse_multisig_proxied_carrier(self) -> None:
        """A multisig member signs the carrier, but the multisig is the proxy."""
        self.output.error(
            "--proxied-carrier cannot apply to a multisig approval",
            help="the multisig, not the member signing the carrier, is the registered "
            "proxy; drop --proxied-carrier",
        )
        raise typer.Exit(2)

    @staticmethod
    def _shield_shortfall_help(
        shortfall: str,
        *,
        semantic_op: str,
        mev_shield_required: bool,
        alpha_eligible: bool,
        proxy_for: Optional[str],
    ) -> str:
        if mev_shield_required:
            return f"{semantic_op} cannot submit unshielded"
        payer = (
            proxy_for
            if proxy_for and shortfall.startswith(f"free TAO of {proxy_for}")
            else "the signing account"
        )
        if alpha_eligible:
            return (
                "pass --no-mev-shield to submit unshielded "
                f"(alpha fees work on the bare call), or fund {payer} with free TAO"
            )
        return f"fund {payer} with free TAO (this call cannot pay transaction fees in alpha)"

    def _plan_signatory_rounds(self, intent):
        """Multi-approval plan when ``--signatory`` was repeated for a saved multisig.

        Returns ``None`` for the ordinary single-signer path. Errors early when
        the refs don't form a valid approval sequence (non-members, duplicates,
        more rounds than the threshold, or a member with no known backend).
        """
        if (
            self._multisig_rounds_active
            or intent.op in ms_helpers._PROXY_ANNOUNCEMENT_FEE_PAYER_OPS
        ):
            return None
        explicit = len(self.signatory_wallets) > 1
        preset = self.wallet_name
        if not explicit and (
            self.signatory_wallet  # a pinned member keeps the single-approval flow
            or self.signer_backend
            or self.signer_address
            or not preset
            or cfg.get_multisig(preset) is None
        ):
            return None
        if explicit and (not preset or cfg.get_multisig(preset) is None):
            self.output.error(
                f"--signatory was repeated, but -w {preset!r} is not in this "
                "environment's multisig book (`btcli multisig list`)",
                help="pass -w <saved-multisig-name>, or one --signatory per invocation",
            )
            raise typer.Exit(2)
        try:
            threshold, signatories, _refs = ms_helpers.resolve_multisig_preset(self, preset)
            if explicit:
                rounds = ms_helpers.plan_signatory_rounds(
                    self,
                    self.signatory_wallets,
                    signatories=signatories,
                    threshold=threshold,
                    preset=preset,
                )
            else:
                rounds = ms_helpers.plan_default_rounds(
                    self, signatories=signatories, threshold=threshold
                )
                if rounds is None:
                    return None
                self.output.message(
                    "[dim]no --signatory given — approvals planned from local wallets "
                    "and address-book signer tags[/dim]"
                )
        except ValueError as error:
            self.output.error(str(error))
            raise typer.Exit(2) from error
        return preset, threshold, signatories, rounds

    def _submit_signatory_rounds(self, intent, plan, **submit_kwargs):
        """Collect several multisig approvals in order, in one invocation.

        Each round is a full ordinary submission — wrap, sign, submit, render —
        with that member's identity and backend applied. Only the first round
        prompts: rounds after the first approve round 1's exact call bytes, so
        one confirmation covers them all. A failed round leaves the earlier
        approvals pending on-chain (the round-1 followup already printed how
        to finish). The loop stops early when an approval reaches the
        threshold (members may have approved before this run), so a finished
        operation is never re-opened.
        """
        preset, threshold, signatories, rounds = plan
        sequence = " → ".join(f"{name} ({backend})" for name, _ss58, backend in rounds)
        self.output.step(
            "approvals", f"{len(rounds)} in this run for {preset}: {sequence}", state="info"
        )
        # MEV shielding chains fine: a shielded round returns the *decrypted*
        # inner extrinsic's receipt (Executor._resolve_shielded_inner), so the
        # approval is already on-chain before the next round starts.
        self._multisig_rounds_active = True
        snapshot = (
            self.wallet_name,
            self.wallet_given,
            self.multisig_wallet_name,
            self.signatory_wallet,
            self.signer_backend,
            self.signer_address,
            self.assume_yes,
        )
        result = None
        try:
            last = len(rounds) - 1
            for index, (name, ss58, backend) in enumerate(rounds):
                if index:
                    call_hash = (result.data or {}).get("multisig_call_hash") if result else None
                    self.run(
                        functools.partial(
                            ms_helpers.await_pending_visible,
                            signatories=signatories,
                            threshold=threshold,
                            call_hash=call_hash,
                        )
                    )
                    # Same call, different member: the round-1 confirmation
                    # covers the rest of the run.
                    self.assume_yes = True
                self._rounds_index = index
                self._rounds_total = len(rounds)
                self.wallet_name = preset
                self.wallet_given = True
                self.multisig_wallet_name = None
                self.signatory_wallet = name if backend == "wallet" else ss58
                self.signer_backend = None if backend == "wallet" else backend
                self.signer_address = (
                    None if backend == "wallet" else name if backend == "vault" else ss58
                )
                self._vault_signer = None
                self._ledger_signer = None
                self.reset_extension_session()
                if not self.dry_run:
                    self.output.step(
                        f"approval {index + 1} of {threshold}",
                        f"{name} via {backend}",
                        state="active",
                    )
                try:
                    result = self.submit(intent, **submit_kwargs)
                except typer.Exit:
                    # A failed round already rendered its error; the earlier
                    # approvals of this run are still pending on-chain.
                    if index:
                        self.output.message(
                            "[dim]the earlier approval(s) remain pending — "
                            "`btcli multisig pending` shows co-signer commands "
                            "to finish or cancel[/dim]"
                        )
                    raise
                if result is None:
                    # Dry run previews the first approval only.
                    return None
                if self._rounds_call_data is None:
                    # Pin round 1's exact inner call bytes: later rounds must
                    # approve the identical call or the hashes won't match.
                    self._rounds_call_data = (result.data or {}).get("multisig_call_data")
                if index < last and ms_helpers.multisig_executed(result.events):
                    # The threshold was already met (members can approve
                    # outside this run); another as_multi would open a fresh
                    # operation and risk running the call twice. This round
                    # rendered only a one-liner, so show the full receipt.
                    self.output.message(
                        f"[green]the call executed after {index + 1} approval(s) — "
                        "skipping the remaining signatories[/green]"
                    )
                    self.output.result(result, intent.summary())
                    break
        finally:
            self._multisig_rounds_active = False
            self._rounds_call_data = None
            self._rounds_index = None
            self._rounds_total = None
            (
                self.wallet_name,
                self.wallet_given,
                self.multisig_wallet_name,
                self.signatory_wallet,
                self.signer_backend,
                self.signer_address,
                self.assume_yes,
            ) = snapshot
        return result

    async def _shield_outer_fee_shortfall(
        self,
        client: Client,
        fee_payer_ss58: str,
        *,
        call=None,
        intent=None,
        wallet=None,
        proxy_for=None,
        proxy_type=None,
        account_registration: bool,
        proxied_carrier=False,
    ) -> Optional[str]:
        """Warning text when free TAO cannot cover a MevShield carrier fee.

        Returns ``None`` when the payer looks able to cover it (or the check
        cannot run). The outer ``submit_encrypted`` call has no netuid, so the
        fee pallet cannot fall back to alpha — unlike bare ``remove_stake``.
        With ``proxied_carrier`` the carrier is quoted with its ``Proxy.proxy``
        wrapper, and checked against ``proxy_for`` when its RealPaysFee
        opt-in for the signer makes it the payer.
        """
        alpha_eligible = intent is None or _can_pay_fee_in_alpha(
            intent, proxy_for, account_registration
        )
        carrier = (
            {"carrier_real": proxy_for, "carrier_proxy_type": proxy_type}
            if proxied_carrier and proxy_for is not None
            else {}
        )
        signer_ss58 = fee_payer_ss58
        # Pin payer selection and free-balance reads to one head so a mid-check
        # RealPaysFee revoke cannot mix states (matches executor preview).
        fee_pin: Optional[str] = None
        if carrier:
            from ..shielding import shield_carrier_fee_payer

            fee_pin = await client._substrate.block_hash()
            fee_payer_ss58 = await shield_carrier_fee_payer(
                client._substrate,
                real=proxy_for,
                delegate=signer_ss58,
                block_hash=fee_pin,
            )

        async def _free_tao(address: str) -> Balance:
            if fee_pin is None:
                return await client.balances.get(address)
            account = await client._substrate.query(
                "System", "Account", [address], block_hash=fee_pin
            )
            return Balance.from_rao(int(((account or {}).get("data") or {}).get("free") or 0))

        whose = "free TAO" if fee_payer_ss58 == signer_ss58 else f"free TAO of {fee_payer_ss58}"
        try:
            free = await _free_tao(fee_payer_ss58)
            if call is None:
                plan = await client.plan(intent, wallet, proxy_for=proxy_for, proxy_type=proxy_type)
                call = plan.call
            fee_public = (
                public_view(wallet, intent.signer)
                if wallet is not None and intent is not None
                else signer_ss58
            )
            fee = await client.estimate_shielded_carrier_fee(fee_public, call, **carrier)
        except Exception:
            # Best-effort: if we only know free is zero, that is enough to warn.
            try:
                free = await _free_tao(fee_payer_ss58)
            except Exception:
                return None
            if free.rao > 0:
                return None
            if alpha_eligible:
                return (
                    f"{whose} cannot cover the MEV-shield outer carrier fee; alpha "
                    "fees only apply to the unshielded call — use --no-mev-shield"
                )
            return (
                f"{whose} cannot cover the MEV-shield outer carrier fee "
                "(this call cannot pay transaction fees in alpha)"
            )
        if free.rao >= fee.rao:
            return None
        if alpha_eligible:
            return (
                f"{whose} ({free}) cannot cover the MEV-shield outer carrier fee "
                f"(~{fee}); alpha fees only apply to the unshielded call — use "
                "--no-mev-shield"
            )
        return (
            f"{whose} ({free}) cannot cover the MEV-shield outer carrier fee "
            f"(~{fee}); this call cannot pay transaction fees in alpha"
        )

    def _unlock_coldkey(self, wallet):
        """Unlock the wallet coldkey, re-prompting on a wrong password.

        The retry only applies when the password came from an interactive
        prompt; non-interactive sources (env var, password file, Keychain,
        the macOS dialog) would fail identically on a retry, so they keep
        the single attempt and the usual remediation hint.
        """
        try:
            password = wallets.resolve_wallet_password(
                wallet,
                password_file=self.wallet_password_file,
                macos_prompt=self.macos_password,
                keychain=self.keychain_password,
            )
        except ValueError as error:
            self.output.error(str(error))
            raise typer.Exit(1)
        from ..pq_migration import PqMigrationSigner, is_pq_wallet

        if is_pq_wallet(wallet):
            signer = PqMigrationSigner(
                wallet,
                password=password,
                password_file=self.wallet_password_file,
                macos_prompt=self.macos_password,
                keychain=self.keychain_password,
            )
            signer._unlock()
            return signer
        prompted = password is None and sys.stdin.isatty()
        for attempts_left in (2, 1, 0):
            try:
                return wallets.signing_keypair(
                    wallet,
                    "coldkey",
                    password=password,
                    macos_prompt=self.macos_password,
                    keychain=self.keychain_password,
                )
            except ValueError as error:
                wrong = str(error).lower().startswith("wrong password")
                if wrong and prompted and attempts_left:
                    self.output.error("wrong password")
                    continue
                if wrong:
                    self.output.error(
                        "wrong password",
                        help=(
                            "re-save with `btcli wallet keychain save`"
                            if self.keychain_password
                            else "re-run and enter the coldkey password used when "
                            "the key was created"
                        ),
                    )
                else:
                    self.output.error(str(error))
                raise typer.Exit(1)

    async def _attach_multisig_followup(self, client, intent, result: ExtrinsicResult) -> None:
        """After a multisig approve/execute intent, cache the inner call locally
        and attach co-signer instructions (timepoint, ready-to-run commands) so
        reviewers can act straight from `multisig pending`."""
        if not result.success or not result.data.get("multisig_call_hash"):
            return
        try:
            if self.uses_external_signer():
                signer_address = self.external_signer_address()
                if not signer_address:
                    return  # extension account was picked interactively; unknown here
            else:
                wallet = self.wallet()
                signer_address = (
                    wallet.hotkey.ss58_address
                    if intent.signer == "hotkey"
                    else wallet.coldkeypub.ss58_address
                )
            followup = await ms_helpers.multisig_followup_for_intent(
                client, self, intent=intent, result=result, signer_address=signer_address
            )
        except Exception:
            return  # advisory only; never fail a successful submission over it
        if followup:
            result.data["multisig_followup"] = followup

    def run(self, work: Callable[[Client], Awaitable[T]]) -> T:
        """Open a client, run ``work``, and translate SDK/connection errors into
        clean messages with a non-zero exit code (never a traceback).

        While connected, the netuid -> subnet-name cache is refreshed (at most
        once per TTL) concurrently with ``work``, so netuid references render
        as "4 (Targon)" everywhere — including prompts that run offline.

        Every call animates a default braille spinner so slow commands never
        look hung. Commands that narrate phases wrap their ``run`` calls in
        ``output.activity`` themselves; this default one then yields to the
        outer spinner (``activity`` is re-entrant). Interactive prompts
        pause the spinner (see ``pause_live_display``), but still belong
        before ``run``: a prompt inside ``work`` blocks the event loop.
        """

        async def _main() -> T:
            async with Client(
                self.network,
                fallback_endpoints=_endpoint_pool(self.fallback_endpoints),
                archive_endpoints=_endpoint_pool(self.archive_endpoints),
                retry_forever=self.retry_forever,
            ) as client:
                # connect() just loaded the chain's token symbols (disk cache
                # or one map scan); hand them to the renderer so amounts and
                # netuid references carry the real symbols.
                self.output.update_token_symbols(client.token_symbols)
                names_task = (
                    None
                    if cfg.subnet_names_fresh(self.network)
                    else asyncio.create_task(client.read("subnet_names"))
                )
                try:
                    result = await work(client)
                except BaseException:
                    if names_task is not None:
                        names_task.cancel()
                        await asyncio.gather(names_task, return_exceptions=True)
                    raise
                if names_task is not None:
                    # names are cosmetic; never fail a command over them
                    with contextlib.suppress(Exception):
                        self.output.update_subnet_names(await names_task)
                return result

        try:
            with self.output.activity(f"querying {self.network}…"):
                return asyncio.run(_main())
        except (BittensorError, ValueError) as error:
            # A raised ChainError carries the same diagnostics a failed
            # ExtrinsicResult would (remediation, docs page with source links)
            # — print them instead of the bare message.
            if isinstance(error, ChainError):
                self.output.chain_error(error)
            elif isinstance(error, RpcPolicyError):
                retry = None
                if error.retry_after:
                    retry = (
                        f"wait {error.retry_after} seconds, then retry"
                        if error.retry_after.isdigit()
                        else f"retry after {error.retry_after}"
                    )
                self.output.error(
                    str(error),
                    help=retry or "reduce the request or connection rate, then retry",
                )
            elif isinstance(error, RpcConnectionError):
                self.output.error(
                    f"could not reach {self.network}: {error}",
                    help="check the endpoint and network connection, then retry",
                )
            elif isinstance(error, PolicyError):
                self.output.error(
                    str(error),
                    help=REMEDIATION[ErrorCode.POLICY_VIOLATION],
                    see=error_docs_url(ErrorCode.POLICY_VIOLATION.value),
                )
            elif str(error).lower().startswith("wrong password"):
                self.output.error(
                    "wrong password",
                    help=(
                        "re-save with `btcli wallet keychain save`"
                        if self.keychain_password
                        else "re-run and enter the coldkey password used when the key was created"
                    ),
                )
            else:
                self.output.error(str(error))
            raise typer.Exit(1) from error
        except BridgeError as error:
            self.output.error(str(error))
            raise typer.Exit(1) from error
        except LedgerError as error:
            self.output.error(
                str(error),
                help="check the device is connected, unlocked, and the Polkadot app is open",
            )
            raise typer.Exit(1) from error
        except RuntimeError as error:
            if "different loop" in str(error).lower():
                self.output.error("extension bridge connection lost", help="retry the command")
                raise typer.Exit(1) from error
            raise
        except TypeError as error:
            self.output.error(str(error))
            raise typer.Exit(1) from error
        except (ConnectionError, TimeoutError, OSError) as error:
            detail = str(error).strip() or "the connection timed out without a response"
            self.output.error(f"could not reach {self.network}: {detail}")
            raise typer.Exit(1) from error
        except KeyboardInterrupt as error:
            self.output.message("aborted.")
            raise typer.Exit(130) from error

    def confirm(self, prompt: str, *, indent: int = 2) -> None:
        """Gate a state-changing action. ``--yes`` skips it; a non-interactive
        session without ``--yes`` is refused rather than left hanging on a prompt."""
        if self.assume_yes:
            return
        if self.output.json_mode or not sys.stdin.isatty():
            self.output.error(
                "refusing to submit without confirmation",
                help="pass `--yes` to skip the prompt in non-interactive sessions",
            )
            raise typer.Exit(1)
        try:
            accepted = self.output.confirm(prompt, indent=indent)
        except (KeyboardInterrupt, EOFError):
            self.output.message("aborted.")
            raise typer.Exit(130)
        if not accepted:
            self.output.message("aborted.")
            raise typer.Exit(1)


def _coldkey_encrypted(wallet) -> bool:
    """Whether the wallet's coldkey file exists and is password-protected."""
    try:
        return bool(wallet.coldkey_file.is_encrypted())
    except Exception:
        return False


def _hotkey_encrypted(wallet) -> bool:
    """Whether the wallet's hotkey file exists and is password-protected."""
    try:
        return bool(wallet.hotkey_file.is_encrypted())
    except Exception:
        return False


def _endpoint_pool(value: Optional[str]) -> Optional[list[str]]:
    """Parse a comma-separated endpoint list.

    None -> None (the network's public defaults apply); "none"/"off" -> []
    (pinned to the primary endpoint); otherwise the listed ws(s):// URLs.
    """
    if value is None:
        return None
    text = value.strip()
    if text.lower() in ("none", "off"):
        return []
    return [url.strip() for url in text.split(",") if url.strip()]


def ctx_of(ctx: typer.Context) -> AppContext:
    """Fetch the AppContext built by the root callback."""
    return ctx.obj
