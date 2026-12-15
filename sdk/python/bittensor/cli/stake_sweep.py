"""`btcli stake remove --all`: bulk sweep across local wallets or all positions.

`stake remove` is the generated ``remove_stake`` command (the same one as
`tx remove-stake`). Without an explicit bulk-scope flag it keeps the exact
single-position behaviour (prompting or refusing missing `--hotkey`/`--netuid`).

Passing `--all --all-positions -w NAME` sweeps every eligible position of that
wallet across all subnets and hotkeys; passing `--all --all-wallets` sweeps
every local wallet on disk, minus any `--exclude`d wallet. Each wallet's
positions exit together in one atomic transaction signed by that wallet's own
coldkey (the `stake unstake-all --all-hotkeys` pattern), built from the same
``remove_stake`` intent, so slippage protection (5% by default) and the MEV
shield apply to every exit.

Positions are read live first, and each exit unstakes ``all`` of what the
chain holds at build time, so a re-run only touches what is still staked.
Stake the chain would not release is left out: one refused exit would revert
everything else its wallet unstakes.
"""

from __future__ import annotations

import asyncio
import dataclasses
import inspect
import sys
from collections import Counter
from dataclasses import dataclass, fields
from itertools import groupby
from typing import Any, Optional, cast

import typer
from rich.text import Text

from .. import config as cfg
from .. import wallets as wallet_store
from .._generated import storage as st
from ..balance import Balance
from ..client import Client
from ..intents import RemoveStake
from ..intents.base import Intent, IntentPreflight
from ..intents.staking import DEFAULT_RATE_TOLERANCE
from ..receiving import account_for_read
from ..result import BittensorError
from ..signing import public_view
from ..sp_core import ss58_decode
from . import globals as g
from .context import AppContext, ctx_of
from .helpers import fetch_coldkey_balances_and_valuations, list_coldkeys, local_address_names
from .multisig_helpers import _has_coldkey_secret
from .output import Output, _bidi_isolate
from .stake_exit import _StakeExitBatch
from .tx import intent_command

# Without --include-small, positions worth less than this (spot TAO) stay put.
DEFAULT_MIN_VALUE_TAO = 0.05
# With --include-small, only positions worth less than about one unstake fee
# stay put: exiting them would cost roughly what they are worth.
SMALL_MIN_VALUE_TAO = 0.0001

_INTENT_FIELDS = {f.name for f in fields(RemoveStake)}

_SWEEP_HELP = (
    "\n\nFor bulk exits across all subnets and hotkeys, combine `--all` with an "
    "explicit scope flag: `--all-positions -w NAME` sweeps one wallet, or "
    "`--all-wallets` sweeps every local wallet on disk. Each wallet's positions "
    "exit in one atomic transaction its own coldkey signs. Positions worth under "
    f"τ{DEFAULT_MIN_VALUE_TAO} stay put unless `--include-small` is given (it "
    f"keeps only those under τ{SMALL_MIN_VALUE_TAO}, about one fee); `--exclude` "
    "leaves named wallets untouched with `--all-wallets`, and positions that cannot "
    "leave in full (locked stake, miner collateral) stay put. A re-run only touches "
    "what is still staked."
)


@dataclass(frozen=True)
class _Scope:
    """The local wallets a sweep covers, as ``(name, coldkey_ss58)``."""

    swept: list[tuple[str, str]]
    excluded: list[tuple[str, str]]
    watch_only: list[tuple[str, str]]


@dataclass(frozen=True)
class _Position:
    """One live stake position of a local wallet, valued in TAO at spot."""

    wallet: str
    coldkey: str
    hotkey: str
    netuid: int
    stake: Balance
    value: Balance


@dataclass(frozen=True)
class _Plan:
    """What a sweep unstakes, and what it leaves alone and why."""

    exits: list[_Position]
    excluded: list[_Position]
    watch_only: list[_Position]
    small: list[_Position]
    locked: list[_Position]


def _count(number: int, noun: str) -> str:
    return f"{number} {noun}{'' if number == 1 else 's'}"


def _parse_exclude(values: Optional[list[str]]) -> list[str]:
    """Parse ``--exclude a,b --exclude c``; reject empty or blank tokens."""
    if values is None:
        return []
    names: list[str] = []
    for value in values:
        parts = [part.strip() for part in value.split(",")]
        if not value.strip() or any(not part for part in parts):
            raise ValueError(
                "`--exclude` requires a non-empty wallet name (no empty or blank entries)"
            )
        names.extend(parts)
    return names


def _wallet_flag_given(ctx: typer.Context, subcommand_wallet: Optional[str]) -> bool:
    """Whether `-w` / `--wallet` was passed explicitly on the command line."""
    if subcommand_wallet is not None:
        return True
    source = ctx.find_root().get_parameter_source("wallet_name")
    return source is not None and source.name == "COMMANDLINE"


# -- scope and usage checks (nothing is read from the chain yet) --------------


def _check_sweep_flags(
    app_ctx: AppContext,
    options: dict[str, Any],
    *,
    all_positions: bool,
    all_wallets: bool,
    wallet_flag_given: bool,
    exclude_raw: Optional[list[str]],
) -> None:
    """Validate explicit bulk-scope flags before parsing or reading anything."""
    out = app_ctx.output
    if not options.get("all_amount"):
        scope_flag = "`--all-wallets`" if all_wallets else "`--all-positions`"
        out.error(
            f"{scope_flag} requires `--all`",
            help=f"pass `--all` alongside {scope_flag} to confirm full-position exits",
        )
        raise typer.Exit(2)
    if options.get("hotkey_ss58") is not None or options.get("netuid") is not None:
        out.error(
            "`--all-positions` and `--all-wallets` cannot be combined with `--hotkey` or `--netuid`"
        )
        raise typer.Exit(2)
    if all_positions and all_wallets:
        out.error("`--all-positions` and `--all-wallets` are mutually exclusive")
        raise typer.Exit(2)
    if all_wallets:
        if wallet_flag_given:
            out.error("pass `-w` with `--all-positions`, or `--all-wallets` without `-w`")
            raise typer.Exit(2)
    else:
        if exclude_raw is not None:
            out.error("`--exclude` only applies with `--all-wallets`")
            raise typer.Exit(2)
        if all_positions and not app_ctx.wallet_given:
            out.error(
                "`--all-positions` requires a wallet (`-w NAME` or `BT_WALLET`)",
                help="pass `-w NAME` to sweep one wallet, or `--all-wallets` to sweep "
                "every local wallet on disk",
            )
            raise typer.Exit(2)


def _check_usage(app_ctx: AppContext, options: dict[str, Any]) -> None:
    """Refuse what a sweep cannot honour, before it reads or prints anything."""
    out = app_ctx.output
    amount = options.get("amount_alpha")
    if amount is not None and str(amount).strip().lower() not in ("", "all"):
        out.error("pass `--amount-alpha` or `--all`, not both")
        raise typer.Exit(2)
    other_signers = {
        "`--proxy-for`": app_ctx.proxy_for not in (None, "self"),
        "`--force-proxy-type`": app_ctx.force_proxy_type is not None,
        "`--proxied-carrier`": app_ctx.proxied_carrier,
        "`--signatory`": bool(app_ctx.signatory_wallet or app_ctx.signatory_wallets),
        "an external signer": app_ctx.uses_external_signer(),
    }
    given = [flag for flag, present in other_signers.items() if present]
    if given:
        out.error(
            f"`stake remove --all` signs with each local wallet's own coldkey: "
            f"{' and '.join(given)} cannot apply",
            help="for one coldkey behind a proxy, a multisig or an external signer, use "
            "`btcli stake unstake-all --all-hotkeys`",
        )
        raise typer.Exit(2)
    try:
        _exit_intent("", 0, options)
    except (BittensorError, ValueError) as error:
        out.error(str(error))
        raise typer.Exit(2) from error


def _canonical_coldkey_key(app_ctx: AppContext, coldkey: str) -> bytes:
    """Canonical 32-byte public key for a coldkey regardless of SS58 prefix or receiving format."""
    return bytes(ss58_decode(app_ctx.identity_address(coldkey)))


def _wallet_scope(app_ctx: AppContext, exclude: list[str], *, all_wallets: bool) -> _Scope:
    """The wallets to sweep, to leave out, and to only preview.

    Exclusion matches by canonical 32-byte coldkey public key, so another wallet
    directory holding the same key under a different name, SS58 prefix, or
    receiving-address encoding cannot slip through. A coldkey held by several
    directories is swept once, through one that can sign for it.
    """
    local = list_coldkeys(app_ctx.wallet_path)
    by_name = dict(local)
    unknown = [name for name in exclude if name not in by_name]
    if unknown:
        app_ctx.output.error(
            f"--exclude: no wallet named {', '.join(map(repr, unknown))} in {app_ctx.wallet_path}",
            note=f"wallets on disk: {', '.join(sorted(by_name)) or 'none'}",
        )
        raise typer.Exit(2)

    def can_sign(name: str) -> bool:
        return _has_coldkey_secret(app_ctx, name)

    if not all_wallets:
        scope = [_named_wallet(app_ctx, by_name)]
    else:
        holders: dict[bytes, list[tuple[str, str]]] = {}
        for name, coldkey in local:
            holders.setdefault(_canonical_coldkey_key(app_ctx, coldkey), []).append((name, coldkey))
        scope = [
            next(((n, ck) for n, ck in entries if can_sign(n)), entries[0])
            for entries in holders.values()
        ]
    if not scope:
        app_ctx.output.error(f"no wallets found in {app_ctx.wallet_path}")
        raise typer.Exit(1)
    excluded_keys = {_canonical_coldkey_key(app_ctx, by_name[name]) for name in exclude}
    kept_in = [
        wallet
        for wallet in scope
        if _canonical_coldkey_key(app_ctx, wallet[1]) not in excluded_keys
    ]
    # A dry run signs nothing, so a watch-only wallet can still be previewed.
    signable = [wallet for wallet in kept_in if app_ctx.dry_run or can_sign(wallet[0])]
    return _Scope(
        swept=signable,
        excluded=[
            wallet
            for wallet in scope
            if _canonical_coldkey_key(app_ctx, wallet[1]) in excluded_keys
        ],
        watch_only=[wallet for wallet in kept_in if wallet not in signable],
    )


def _named_wallet(app_ctx: AppContext, by_name: dict[str, str]) -> tuple[str, str]:
    """The one wallet `-w` (or ``BT_WALLET``) names; it must be able to sign."""
    name = app_ctx.wallet_name
    if name not in by_name:
        app_ctx.output.error(
            f"wallet {name!r} is not on disk",
            help="`stake remove --all` signs with local wallets (`btcli wallet list` shows them)",
        )
        raise typer.Exit(2)
    if not app_ctx.dry_run and not _has_coldkey_secret(app_ctx, name):
        app_ctx.output.error(
            f"wallet {name!r} has no coldkey to sign with",
            help="`--dry-run` previews a watch-only wallet",
        )
        raise typer.Exit(2)
    return name, by_name[name]


def _refuse_multisig_names(
    app_ctx: AppContext, swept: list[tuple[str, str]], *, all_wallets: bool
) -> None:
    """Refuse a wallet whose name is also a saved multisig's.

    ``submit`` reads such a name as the multisig, so the exits planned for the
    wallet's own stake would become approvals to unstake the multisig's.
    """
    taken = [name for name, _ in swept if cfg.get_multisig(name) is not None]
    if not taken:
        return
    leave_out = f", or leave it out with `--exclude {','.join(taken)}`"
    app_ctx.output.error(
        f"wallet name is also a saved multisig's: {', '.join(map(repr, taken))}",
        note="signing under that name would act on the multisig's stake, not the wallet's",
        help="rename the wallet or the multisig (`btcli multisig list`)"
        + (leave_out if all_wallets else ""),
    )
    raise typer.Exit(2)


def _require_confirmable(app_ctx: AppContext) -> None:
    """Refuse now what the first confirmation would refuse after planning."""
    if app_ctx.assume_yes or app_ctx.dry_run:
        return
    if app_ctx.output.json_mode or not sys.stdin.isatty():
        app_ctx.output.error(
            "refusing to submit without confirmation",
            help="pass `--yes` to skip the prompts in non-interactive sessions, or "
            "`--dry-run` to preview",
        )
        raise typer.Exit(1)


# -- the plan -----------------------------------------------------------------


async def _read_plan(
    client: Client, scope: _Scope, minimum: float, *, claim: bool = False
) -> _Plan:
    """Sort every live position into exits and what stays put, at one block."""
    wallets = [*scope.swept, *scope.excluded, *scope.watch_only]
    _, valuations = await fetch_coldkey_balances_and_valuations(client, wallets)

    def held(group: list[tuple[str, str]]) -> list[_Position]:
        return [
            _Position(
                name,
                coldkey,
                position.hotkey,
                position.netuid,
                position.stake,
                valuations[coldkey].spot_value(position.stake),
            )
            for name, coldkey in group
            for position in valuations[coldkey].positions
            if position.stake.rao > 0
        ]

    swept = sorted(held(scope.swept), key=lambda position: (position.wallet, -position.value.rao))
    block = next(iter(valuations.values())).block
    exits, locked = await _split_locked(
        client,
        block,
        [position for position in swept if position.value.tao >= minimum],
        claim=claim,
    )
    return _Plan(
        exits=exits,
        excluded=held(scope.excluded),
        watch_only=held(scope.watch_only),
        small=[position for position in swept if position.value.tao < minimum],
        locked=locked,
    )


async def _split_locked(
    client: Client, block: int, wanted: list[_Position], *, claim: bool = False
) -> tuple[list[_Position], list[_Position]]:
    """``(exits, locked)``: the positions that can leave in full, and the rest.

    A conviction lock or miner collateral pins part of a coldkey's stake on a
    subnet, a root unlock hold pins recently updated root (netuid 0) positions
    (and prevents atomic ``--claim`` + unstake), and a dissolving subnet
    releases nothing. Locks count against the coldkey's total there, so the
    largest positions leave for as long as what remains still covers the lock;
    collateral and root holds pin their own hotkey.
    """
    if not wanted:
        return [], []
    view = await client.at(block)
    by_subnet: dict[tuple[str, int], list[_Position]] = {}
    for position in wanted:
        by_subnet.setdefault((position.coldkey, position.netuid), []).append(position)
    coldkeys = list(dict.fromkeys(coldkey for coldkey, _ in by_subnet))
    accounts = dict(zip(coldkeys, await account_for_read(client, coldkeys)))
    rows = await asyncio.gather(
        *(
            view.read(
                "stake_availability_for_coldkey",
                coldkey_ss58=accounts[coldkey],
                netuids=[netuid for owner, netuid in by_subnet if owner == coldkey],
            )
            for coldkey in coldkeys
        )
    )
    stays: set[_Position] = set()
    non_root_netuids = list(dict.fromkeys(netuid for _, netuid in by_subnet if netuid != 0))
    if non_root_netuids:
        subtoken_flags = await view.query_batch(
            st.SubtensorModule.SubtokenEnabled, [[netuid] for netuid in non_root_netuids]
        )
        disabled_netuids = {
            netuid for netuid, enabled in zip(non_root_netuids, subtoken_flags) if enabled is False
        }
        if disabled_netuids:
            for (_, netuid), group in by_subnet.items():
                if netuid in disabled_netuids:
                    stays.update(group)
    root_positions = [position for position in wanted if position.netuid == 0]
    if root_positions:
        interval = int(await view.query(st.SubtensorModule.RootStakeUnlockInterval) or 0)
        if interval > 0:
            if claim:
                # claim_root_with_hotkey refreshes LastColdkeyHotkeyStakeBlock,
                # so claim-then-unstake cannot run atomically while the hold is active.
                stays.update(root_positions)
            else:
                stamps = await view.query_batch(
                    st.SubtensorModule.LastColdkeyHotkeyStakeBlock,
                    [[accounts[position.coldkey], position.hotkey] for position in root_positions],
                )
                for position, stamp in zip(root_positions, stamps):
                    if max(block - int(stamp or 0), 0) < interval:
                        stays.add(position)
    for coldkey, availability in zip(coldkeys, rows):
        seen_netuids: set[int] = set()
        for row in availability:
            netuid = row["netuid"]
            seen_netuids.add(netuid)
            free = row["available"].rao
            group = by_subnet[coldkey, netuid]
            if free <= 0:
                stays.update(group)
                continue
            if row["total"].rao > 0 and free >= row["total"].rao:
                continue
            bonds = await view.query_batch(
                st.SubtensorModule.MinerCollateral,
                [[position.netuid, position.hotkey, accounts[coldkey]] for position in group],
            )
            for position, bond in zip(group, bonds):
                if position in stays:
                    continue
                bonded = int((bond or {}).get("locked") or 0) > 0
                if bonded or position.stake.rao > free:
                    stays.add(position)
                else:
                    free -= position.stake.rao
        for owner, netuid in by_subnet:
            if owner == coldkey and netuid not in seen_netuids:
                stays.update(by_subnet[owner, netuid])
    return (
        [position for position in wanted if position not in stays],
        [position for position in wanted if position in stays],
    )


# -- what the user sees before confirming -------------------------------------


def _explain_left_alone(out: Output, plan: _Plan, minimum: float, include_small: bool) -> None:
    for group, kind in ((plan.excluded, "excluded"), (plan.watch_only, "watch-only")):
        if group:
            names = ", ".join(sorted({position.wallet for position in group}))
            out.message(f"leaving {len(group)} position(s) in {kind} wallet(s) {names} alone")
    if plan.small:
        hint = (
            "the fee would eat them" if include_small else "add --include-small to unstake them too"
        )
        out.message(f"leaving {len(plan.small)} position(s) worth under τ{minimum} alone ({hint})")
    if plan.locked:
        places = (f"{position.wallet} on subnet {position.netuid}" for position in plan.locked)
        where = ", ".join(dict.fromkeys(places))
        out.message(
            f"leaving {len(plan.locked)} position(s) alone that cannot leave in full: {where} "
            "(conviction lock, miner collateral, root unlock hold or a dissolving subnet). "
            "`btcli query stake-availability -w WALLET --netuid N` shows the free part; "
            "unstake it with "
            "`btcli stake remove --proxy-for self -w WALLET --hotkey H --netuid N --amount-alpha A`"
        )


def _show_plan(
    app_ctx: AppContext, exits: list[_Position], minimum: float, *, all_wallets: bool
) -> None:
    out = app_ctx.output
    names = local_address_names(app_ctx.wallet_path)
    rows = []
    for position in exits:
        rows.append(
            [
                position.wallet,
                out.subnet_text(position.netuid, symbol=False),
                names.get(position.hotkey) or f"{position.hotkey[:8]}…",
                f"{position.stake.amount:,.9f}",
                f"{position.value.amount:,.9f}",
                # Last on the row: a right-to-left symbol (ת, ש) before the
                # amounts lets a bidi terminal reorder them.
                Text(_bidi_isolate(out.unit(position.netuid)), style="dim"),
            ]
        )
    total = sum(position.value.amount for position in exits)
    n_wallets = len({position.wallet for position in exits})
    title = (
        "stake remove --all --all-wallets" if all_wallets else "stake remove --all --all-positions"
    )
    out.columns(
        title,
        ["wallet", "netuid", "hotkey", "stake (α)", "value (τ)", ""],
        rows,
        right_align={3, 4},
        footer=(
            f"[dim]{_count(len(exits), 'position')} in {_count(n_wallets, 'wallet')}  ·  "
            f"τ{total:,.4f} at spot (excl. slippage/fees)  ·  "
            f"positions worth τ{minimum} or more[/dim]"
        ),
    )


def _note_shared_price_limits(out: Output, exits: list[_Position], options: dict[str, Any]) -> None:
    """Flag wallets exiting one subnet through several hotkeys.

    Each exit's price limit is set from the pool price when its transaction is
    built, before any of them executes, so exits on one subnet add up against
    the same tolerance. Root is 1:1 and has no price to move.
    """
    crowded = Counter((position.wallet, position.netuid) for position in exits if position.netuid)
    shared = [(wallet, netuid, n) for (wallet, netuid), n in crowded.items() if n > 1]
    if not shared:
        return
    where = ", ".join(f"{n} exits of {wallet} on subnet {netuid}" for wallet, netuid, n in shared)
    if options.get("slippage_protection") is False:
        risk = "each one moves the price for the next, with no price limit"
    else:
        tolerance = options.get("rate_tolerance")
        tolerance = DEFAULT_RATE_TOLERANCE if tolerance is None else tolerance
        risk = (
            "their price limits all start from the price before the transaction, so if "
            f"together they move the price more than {tolerance:.2%} the wallet's whole "
            "transaction fails"
        )
    out.message(f"[dim]note: {where}: {risk}[/dim]")


def _warn_scope(app_ctx: AppContext, scope: _Scope, *, all_wallets: bool) -> None:
    """Say in bold red how far the sweep reaches, before anything is confirmed."""
    out = app_ctx.output
    fate = "would be unstaked" if app_ctx.dry_run else "will be unstaked"
    out.message("")
    if all_wallets:
        count = _count(len(scope.swept), "wallet")
        left_out = ", ".join(name for name, _ in scope.excluded)
        out.alert(
            f"WARNING: ALL WALLETS: --all-wallets was set, so every wallet on disk "
            f"{fate} ({count}{f', not {left_out}' if left_out else ''})"
        )
    out.alert(f"WARNING: ALL SUBNETS: positions on every subnet {fate}")
    out.message("")


# -- submitting ---------------------------------------------------------------

# How one wallet's submission ended. A wallet that was never sent (declined, or
# refused before signing) cannot land later; one that failed after that can.
_DONE, _UNSENT, _FAILED = "done", "unsent", "failed"


class _WeightAddressView:
    """Public-only keypair shape for ``estimate_weight`` outside ``_FeePeriodView``."""

    crypto_type = 1  # sr25519

    def __init__(self, address: str) -> None:
        self.ss58_address = address
        self.public_key = bytes(ss58_decode(address))


async def _extrinsic_weight_block(
    substrate: Any,
    call: Any,
    fee_payer: str,
    *,
    wallet: str,
    positions: int,
) -> tuple[Optional[str], Optional[str]]:
    """Refuse an atomic sweep batch whose total weight exceeds ``System.BlockWeights``.

    Mirrors ``frame_system::CheckWeight::check_extrinsic_weight``: compares
    ``TransactionPaymentApi_query_info``'s ``total_weight()`` (call plus
    extension weight) against ``per_class.normal.max_extrinsic`` before
    confirmation or MEV-shield carrier submission.
    """
    if call is None:
        return None, None
    try:
        block_weights = await substrate.constant("System", "BlockWeights")
        per_class = block_weights.get("per_class") if isinstance(block_weights, dict) else None
        normal = per_class.get("normal") if isinstance(per_class, dict) else None
        max_extrinsic = normal.get("max_extrinsic") if isinstance(normal, dict) else None
        if not isinstance(max_extrinsic, dict):
            return None, None
        max_ref = max_extrinsic.get("ref_time")
        max_proof = max_extrinsic.get("proof_size")
        if max_ref is None and max_proof is None:
            return None, None
        keypair = getattr(substrate, "signer", None) or _WeightAddressView(fee_payer)
        weight = await substrate.estimate_weight(call, keypair)
        ref_time = int(weight.get("ref_time", 0))
        proof_size = int(weight.get("proof_size", 0))
        exceeded: list[str] = []
        if max_ref is not None and ref_time > int(max_ref):
            exceeded.append(f"ref_time {ref_time:,} > max {int(max_ref):,}")
        if max_proof is not None and proof_size > int(max_proof):
            exceeded.append(f"proof_size {proof_size:,} > max {int(max_proof):,}")
    except Exception as error:
        return None, f"could not verify per-extrinsic weight limit: {error}"
    if not exceeded:
        return None, None
    detail = ", ".join(exceeded)
    lead = (
        f"wallet {wallet!r} has {_count(positions, 'position')} whose combined transaction weight"
        if wallet
        else f"{_count(positions, 'position')} have a combined transaction weight that"
    )
    return (
        f"{lead} exceeds the chain's per-extrinsic weight limit ({detail}); "
        "unstake some positions individually first with "
        "`btcli stake remove --proxy-for self -w WALLET --hotkey H --netuid N --all`, "
        "then re-run"
    ), None


class _StakeSweepBatch(_StakeExitBatch):
    """Atomic bulk sweep batch with a preflight per-extrinsic weight check."""

    def __init__(self, intents: list, wallet_name: str = "") -> None:
        super().__init__(intents=intents)
        self._wallet_name = wallet_name

    async def preflight(
        self, substrate, dispatch_origin: str, fee_payer: str, *, call=None
    ) -> IntentPreflight:
        preview = await super().preflight(substrate, dispatch_origin, fee_payer, call=call)
        block, warning = await _extrinsic_weight_block(
            substrate,
            call,
            fee_payer,
            wallet=self._wallet_name,
            positions=len(self._children),
        )
        if block is not None:
            preview.blocks.append(block)
        if warning is not None:
            preview.warnings.append(warning)
        return preview


def _exit_intent(hotkey: str, netuid: int, options: dict[str, Any]) -> Intent:
    args: dict[str, Any] = {"hotkey_ss58": hotkey, "netuid": netuid, "amount_alpha": "all"}
    for name in ("slippage_protection", "rate_tolerance"):
        if options.get(name) is not None:
            args[name] = options[name]
    # The claim flag redeems root basket yield; it only means something on root.
    if options.get("claim") and netuid == 0:
        args["claim"] = True
    return RemoveStake.from_args(args)


def _wallet_context(app_ctx: AppContext, wallet_name: str) -> AppContext:
    """A context that signs as ``wallet_name`` only, with no state carried over
    from another wallet's submission (multisig rounds, protected routing).

    ``proxy_for="self"`` also covers what ``submit`` may offer afterwards (the
    root claim), so a configured default proxy never takes any of it over.
    """
    return dataclasses.replace(
        app_ctx,
        wallet_name=wallet_name,
        wallet_given=True,
        proxy_for="self",
        multisig_wallet_name=None,
        _multisig_rounds_active=False,
        _protected_chain=None,
        _rounds_call_data=None,
        _rounds_index=None,
        _rounds_total=None,
    )


def _require_own_signer(context: AppContext, signer: Any, wallet: str, coldkey: str) -> None:
    """Last check before signing: the resolved signer is the planned coldkey.

    Inspects the exact signer handle ``submit`` is about to use (without
    reopening by wallet name), pinning its cached public identity before
    signing so a concurrent wallet swap cannot slip past the check.
    """
    expected = context.identity_address(coldkey)
    actual_pub = public_view(signer, "coldkey").ss58_address
    unlocked = (
        getattr(signer, "coldkey", None) if not isinstance(signer, wallet_store.Wallet) else None
    )
    actual_key = unlocked.ss58_address if unlocked is not None else actual_pub
    if context.multisig_wallet_name is not None or actual_pub != expected or actual_key != expected:
        raise BittensorError(
            f"refusing to sign: {wallet!r} no longer stands for the coldkey its exits were "
            f"planned for ({coldkey})"
        )


def _submit_exits(
    app_ctx: AppContext, exits: list[_Position], options: dict[str, Any]
) -> tuple[str, Optional[typer.Exit]]:
    """Submit one wallet's exits: how it ended, and any Ctrl-C to stop at."""
    wallet, coldkey = exits[0].wallet, exits[0].coldkey
    context = _wallet_context(app_ctx, wallet)
    intents = [_exit_intent(position.hotkey, position.netuid, options) for position in exits]
    state = _UNSENT

    def validate_signer(signer: Any) -> None:
        _require_own_signer(context, signer, wallet, coldkey)

    def before_submit() -> None:
        nonlocal state
        state = _FAILED  # from here on it may land, until a result says it did

    def on_result(result: Any) -> None:
        nonlocal state
        state = _DONE if result.success else _FAILED

    try:
        # proxy_for="self": sign directly, never through a configured default
        # proxy, so each wallet only ever spends its own stake.
        context.submit(
            # Batch flattens a root `--claim` exit's own claim-then-unstake
            # batch, which the runtime would reject as nested.
            intents[0]
            if len(intents) == 1
            else _StakeSweepBatch(intents=intents, wallet_name=wallet),
            proxy_for="self",
            summary=f"unstake {_count(len(exits), 'position')} of wallet {wallet}",
            validate_signer=validate_signer,
            before_submit=before_submit,
            on_result=on_result,
        )
    except typer.Exit as stop:
        return state, stop if stop.exit_code == 130 else None
    return _DONE, None


def _report(out: Output, outcome: dict[str, list[str]], dry_run: bool) -> None:
    done, unsent, failed = (", ".join(outcome[state]) for state in (_DONE, _UNSENT, _FAILED))
    if done:
        out.message(f"{'previewed' if dry_run else 'unstaked'}: {done}")
    if unsent:
        out.message(
            f"{'would not go through' if dry_run else 'nothing was submitted for'}: {unsent}"
        )
    if failed:
        out.message(
            f"failed: {failed}. Check `btcli stake list --all` before retrying "
            "(a failed submission can still land); re-running the same command with "
            "your original arguments (including any `--exclude` flags) only touches "
            "what is still staked. A position that keeps failing can exit alone: "
            "`btcli stake remove --proxy-for self -w FAILED_WALLET --hotkey H --netuid N --all`."
        )


def sweep(
    ctx: typer.Context,
    options: dict[str, Any],
    exclude: list[str],
    include_small: bool,
    *,
    all_wallets: bool,
) -> None:
    """Unstake every position of the swept wallets, one transaction per wallet."""
    app_ctx: AppContext = ctx_of(ctx)
    out = app_ctx.output
    _check_usage(app_ctx, options)
    scope = _wallet_scope(app_ctx, exclude, all_wallets=all_wallets)
    if out.json_mode and len(scope.swept) > 1:
        out.error(
            "`--json` covers one wallet at a time here",
            help="pass `--all-positions -w NAME` (one JSON receipt per run)",
        )
        raise typer.Exit(2)
    _refuse_multisig_names(app_ctx, scope.swept, all_wallets=all_wallets)
    _require_confirmable(app_ctx)

    minimum = SMALL_MIN_VALUE_TAO if include_small else DEFAULT_MIN_VALUE_TAO
    plan = app_ctx.run(
        lambda client: _read_plan(client, scope, minimum, claim=bool(options.get("claim")))
    )
    _explain_left_alone(out, plan, minimum, include_small)
    if not plan.exits:
        out.message(f"nothing to unstake worth τ{minimum} or more")
        if out.json_mode:
            out.value(
                {
                    "unstaked_positions": 0,
                    "minimum_value_tao": minimum,
                    "locked_positions": len(plan.locked),
                }
            )
        return
    if not out.json_mode:
        _show_plan(app_ctx, plan.exits, minimum, all_wallets=all_wallets)
    _note_shared_price_limits(out, plan.exits, options)
    _warn_scope(app_ctx, scope, all_wallets=all_wallets)

    groups = [list(group) for _, group in groupby(plan.exits, key=lambda p: p.wallet)]
    outcome: dict[str, list[str]] = {_DONE: [], _UNSENT: [], _FAILED: []}
    for index, exits in enumerate(groups):
        state, stop = _submit_exits(app_ctx, exits, options)
        outcome[state].append(exits[0].wallet)
        if stop is not None:
            outcome[_UNSENT].extend(rest[0].wallet for rest in groups[index + 1 :])
            _report(out, outcome, app_ctx.dry_run)
            raise stop
    _report(out, outcome, app_ctx.dry_run)
    if outcome[_UNSENT] or outcome[_FAILED]:
        raise typer.Exit(1)


def stake_remove_command():
    """`stake remove`: the generated ``remove_stake`` command, plus bulk sweep.

    Without `--all-positions` or `--all-wallets`, the single-position form is
    untouched — it calls the generated command — so missing-selector handling
    and flags stay in sync with `tx remove-stake`.
    """
    single = intent_command("remove_stake")
    base = inspect.signature(single)

    def command(ctx: typer.Context, **kwargs: Any) -> None:
        all_positions = bool(kwargs.pop("all_positions", False))
        all_wallets = bool(kwargs.pop("all_wallets", False))
        exclude_raw = kwargs.pop("exclude", None)
        include_small = bool(kwargs.pop("include_small", False))
        wallet_flag_given = _wallet_flag_given(ctx, kwargs.get("wallet"))
        if all_positions or all_wallets:
            g.apply(ctx, kwargs, skip=_INTENT_FIELDS)
            app_ctx = ctx_of(ctx)
            _check_sweep_flags(
                app_ctx,
                kwargs,
                all_positions=all_positions,
                all_wallets=all_wallets,
                wallet_flag_given=wallet_flag_given,
                exclude_raw=exclude_raw,
            )
            try:
                exclude = _parse_exclude(exclude_raw)
            except ValueError as error:
                app_ctx.output.error(str(error))
                raise typer.Exit(2) from error
            sweep(ctx, kwargs, exclude, include_small, all_wallets=all_wallets)
            return
        if exclude_raw is not None or include_small:
            # Applied first so a trailing `--json` also shapes this error.
            g.apply(ctx, kwargs, skip=_INTENT_FIELDS)
            ctx_of(ctx).output.error(
                "`--exclude` and `--include-small` only apply to a bulk sweep "
                "(`--all --all-positions` or `--all --all-wallets`)"
            )
            raise typer.Exit(2)
        single(ctx, **kwargs)

    params = []
    for param in base.parameters.values():
        if param.name == "all_amount":
            param = param.replace(
                default=typer.Option(
                    False,
                    "--all",
                    help="Unstake the entire position. Combine with --all-positions (-w NAME) "
                    "or --all-wallets to sweep across subnets (see --exclude, --include-small).",
                )
            )
            params.append(param)
            params.extend(
                [
                    inspect.Parameter(
                        "all_positions",
                        inspect.Parameter.KEYWORD_ONLY,
                        default=typer.Option(
                            False,
                            "--all-positions",
                            help="With --all and -w NAME: unstake every eligible position of "
                            "that wallet across all subnets and hotkeys.",
                        ),
                        annotation=bool,
                    ),
                    inspect.Parameter(
                        "all_wallets",
                        inspect.Parameter.KEYWORD_ONLY,
                        default=typer.Option(
                            False,
                            "--all-wallets",
                            help="With --all: unstake every eligible position of every local "
                            "wallet on disk across all subnets and hotkeys.",
                        ),
                        annotation=bool,
                    ),
                    inspect.Parameter(
                        "exclude",
                        inspect.Parameter.KEYWORD_ONLY,
                        default=typer.Option(
                            None,
                            "--exclude",
                            help="With --all --all-wallets: wallets whose stake stays put "
                            "(comma-separated or repeated).",
                        ),
                        annotation=Optional[list[str]],
                    ),
                    inspect.Parameter(
                        "include_small",
                        inspect.Parameter.KEYWORD_ONLY,
                        default=typer.Option(
                            False,
                            "--include-small",
                            help=f"With --all --all-positions / --all-wallets: also unstake "
                            f"positions worth under τ{DEFAULT_MIN_VALUE_TAO} (down to about one "
                            f"fee, τ{SMALL_MIN_VALUE_TAO}).",
                        ),
                        annotation=bool,
                    ),
                ]
            )
            continue
        params.append(param)
    cast(Any, command).__signature__ = base.replace(parameters=params)
    command.__annotations__ = {
        **single.__annotations__,
        "all_positions": bool,
        "all_wallets": bool,
        "exclude": Optional[list[str]],
        "include_small": bool,
    }
    command.__name__ = single.__name__
    command.__doc__ = (single.__doc__ or "") + _SWEEP_HELP
    return command
