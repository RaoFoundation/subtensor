"""`btcli stake remove --all`: exit every stake position of the local wallets.

`stake remove` is the generated ``remove_stake`` command (the same one as
`tx remove-stake`). Given `--all` with no `--hotkey` and no `--netuid`, it
sweeps instead: every wallet on disk, or the one `-w` names, minus any
`--exclude`d wallet. Each wallet's positions exit together in one atomic
transaction signed by that wallet's own coldkey (the `stake unstake-all
--all-hotkeys` pattern), built from the same ``remove_stake`` intent, so
slippage protection (5% by default) and the MEV shield apply to every exit.
Positions are read live first, and each exit unstakes ``all`` of what the
chain holds at build time, so a re-run only touches what is still staked.
"""

from __future__ import annotations

import dataclasses
import inspect
from dataclasses import fields
from itertools import groupby
from typing import Any, Optional, cast

import typer

from ..intents import RemoveStake
from ..intents.base import Intent
from . import globals as g
from .context import AppContext, ctx_of
from .helpers import fetch_coldkey_balances_and_valuations, list_coldkeys, local_address_names
from .stake_exit import _StakeExitBatch
from .tx import intent_command

# Without --include-small, positions worth less than this (spot TAO) stay put.
DEFAULT_MIN_VALUE_TAO = 0.05
# With --include-small, only positions worth less than about one unstake fee
# stay put: exiting them would cost roughly what they are worth.
SMALL_MIN_VALUE_TAO = 0.0001

_INTENT_FIELDS = {f.name for f in fields(RemoveStake)}

_SWEEP_HELP = (
    "\n\nWith `--all` and no `--hotkey` or `--netuid`, unstakes every position of "
    "every local wallet (or of the wallet `-w` names): each wallet's positions "
    f"exit in one atomic transaction its own coldkey signs. Positions worth under "
    f"τ{DEFAULT_MIN_VALUE_TAO} stay put unless `--include-small` is given (it "
    f"keeps only those under τ{SMALL_MIN_VALUE_TAO}, about one fee); `--exclude` "
    "leaves named wallets untouched. A re-run only touches what is still staked."
)


def _excluded_names(values: Optional[list[str]]) -> list[str]:
    """``--exclude a,b --exclude c`` -> ``["a", "b", "c"]``."""
    return [name.strip() for value in values or [] for name in value.split(",") if name.strip()]


def _wallet_scope(
    app_ctx: AppContext, exclude: list[str]
) -> tuple[list[tuple[str, str]], list[tuple[str, str]]]:
    """``(swept, excluded)`` local wallets as ``(name, coldkey_ss58)``.

    Exclusion matches by coldkey, so another wallet directory holding the same
    key cannot slip through under a different name; a coldkey held by several
    wallet directories is swept once, under the first name.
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
    if app_ctx.wallet_given:
        if app_ctx.wallet_name not in by_name:
            app_ctx.output.error(
                f"wallet {app_ctx.wallet_name!r} is not on disk",
                help="`stake remove --all` signs with local wallets "
                "(`btcli wallet list` shows them)",
            )
            raise typer.Exit(2)
        scope = [(app_ctx.wallet_name, by_name[app_ctx.wallet_name])]
    else:
        seen: set[str] = set()
        scope = [w for w in local if not (w[1] in seen or seen.add(w[1]))]
    if not scope:
        app_ctx.output.error(f"no wallets found in {app_ctx.wallet_path}")
        raise typer.Exit(1)
    excluded_keys = {by_name[name] for name in exclude}
    return (
        [wallet for wallet in scope if wallet[1] not in excluded_keys],
        [wallet for wallet in scope if wallet[1] in excluded_keys],
    )


def _wallet_context(app_ctx: AppContext, wallet_name: str) -> AppContext:
    """A context that signs as ``wallet_name`` only, with no state carried over
    from another wallet's submission (multisig rounds, protected routing)."""
    return dataclasses.replace(
        app_ctx,
        wallet_name=wallet_name,
        wallet_given=True,
        multisig_wallet_name=None,
        signatory_wallet=None,
        signatory_wallets=[],
        _multisig_rounds_active=False,
        _protected_chain=None,
        _rounds_call_data=None,
        _rounds_index=None,
        _rounds_total=None,
    )


def _exit_intent(position: Any, options: dict[str, Any]) -> Intent:
    args: dict[str, Any] = {
        "hotkey_ss58": position.hotkey,
        "netuid": position.netuid,
        "amount_alpha": "all",
    }
    for name in ("slippage_protection", "rate_tolerance"):
        if options.get(name) is not None:
            args[name] = options[name]
    # The claim flag redeems root basket yield; it only means something on root.
    if options.get("claim") and position.netuid == 0:
        args["claim"] = True
    return RemoveStake.from_args(args)


def _show_plan(app_ctx: AppContext, exits: list[tuple], minimum: float) -> None:
    out = app_ctx.output
    names = local_address_names(app_ctx.wallet_path)
    rows = []
    for wallet, _, position, value in exits:
        name = out.subnet_names.get(position.netuid)
        label = f"{position.netuid} ({name})" if name else str(position.netuid)
        hotkey = names.get(position.hotkey) or f"{position.hotkey[:8]}…"
        rows.append(
            [
                wallet,
                label,
                hotkey,
                f"{position.stake.amount:,.9f}",
                f"{value.amount:,.9f}",
                # Last on the row: a right-to-left symbol (ת, ش) before the
                # amounts lets a bidi terminal reorder them.
                out.unit(position.netuid),
            ]
        )
    total = sum(value.amount for *_, value in exits)
    n_wallets = len({wallet for wallet, *_ in exits})
    out.columns(
        "stake remove --all",
        ["wallet", "netuid", "hotkey", "stake (α)", "value (τ)", ""],
        rows,
        right_align={3, 4},
        footer=(
            f"[dim]{len(exits)} position{'s' if len(exits) != 1 else ''} in {n_wallets} "
            f"wallet{'s' if n_wallets != 1 else ''}  ·  τ{total:,.4f} at spot "
            f"(excl. slippage/fees)  ·  positions worth τ{minimum} or more[/dim]"
        ),
    )


def sweep(
    ctx: typer.Context, options: dict[str, Any], exclude: list[str], include_small: bool
) -> None:
    """Unstake every position of the swept wallets, one transaction per wallet."""
    app_ctx: AppContext = ctx_of(ctx)
    out = app_ctx.output
    amount = options.get("amount_alpha")
    if amount is not None and str(amount).strip().lower() not in ("", "all"):
        out.error("pass `--amount-alpha` or `--all`, not both")
        raise typer.Exit(2)
    if app_ctx.proxy_for not in (None, "self") or app_ctx.uses_external_signer():
        out.error(
            "`stake remove --all` signs with each local wallet's own coldkey",
            help="for one coldkey behind a proxy or an external signer, use "
            "`btcli stake unstake-all --all-hotkeys`",
        )
        raise typer.Exit(2)

    swept, excluded = _wallet_scope(app_ctx, exclude)
    if out.json_mode and len(swept) > 1:
        out.error(
            "`--json` covers one wallet at a time here",
            help="pass `-w NAME` (one JSON receipt per run)",
        )
        raise typer.Exit(2)
    minimum = SMALL_MIN_VALUE_TAO if include_small else DEFAULT_MIN_VALUE_TAO
    wallets = swept + excluded
    _, valuations = app_ctx.run(
        lambda client: fetch_coldkey_balances_and_valuations(client, wallets)
    )

    exits, small, kept = [], [], []
    for name, coldkey in wallets:
        valuation = valuations[coldkey]
        for position in valuation.positions:
            if position.stake.rao <= 0:
                continue
            entry = (name, coldkey, position, valuation.spot_value(position.stake))
            if (name, coldkey) in excluded:
                kept.append(entry)
            elif entry[3].tao < minimum:
                small.append(entry)
            else:
                exits.append(entry)
    exits.sort(key=lambda entry: (entry[0], -entry[3].rao))

    if kept:
        names = ", ".join(sorted({entry[0] for entry in kept}))
        out.message(f"leaving {len(kept)} position(s) in excluded wallet(s) {names} alone")
    if small:
        hint = (
            "the fee would eat them" if include_small else "add --include-small to unstake them too"
        )
        out.message(f"leaving {len(small)} position(s) worth under τ{minimum} alone ({hint})")
    if not exits:
        out.message(f"nothing to unstake worth τ{minimum} or more")
        if out.json_mode:
            out.value({"unstaked_positions": 0, "minimum_value_tao": minimum})
        return
    if not out.json_mode:
        _show_plan(app_ctx, exits, minimum)

    done: list[str] = []
    failed: list[str] = []
    for (name, _), group in groupby(exits, key=lambda entry: (entry[0], entry[1])):
        positions = [entry[2] for entry in group]
        intents = [_exit_intent(position, options) for position in positions]
        intent = intents[0] if len(intents) == 1 else _StakeExitBatch(intents=intents)
        count = f"{len(positions)} position{'s' if len(positions) != 1 else ''}"
        try:
            # proxy_for="self": sign directly, never through a configured
            # default proxy, so each wallet only ever spends its own stake.
            _wallet_context(app_ctx, name).submit(
                intent, proxy_for="self", summary=f"unstake {count} of wallet {name}"
            )
        except typer.Exit as stop:
            if stop.exit_code == 130:
                _report(out, done, [*failed, name], app_ctx.dry_run)
                raise
            failed.append(name)
            continue
        done.append(name)

    _report(out, done, failed, app_ctx.dry_run)
    if failed:
        raise typer.Exit(1)


def _report(out: Any, done: list[str], failed: list[str], dry_run: bool) -> None:
    if done:
        out.message(f"{'previewed' if dry_run else 'unstaked'}: {', '.join(done)}")
    if failed:
        out.message(
            f"not unstaked: {', '.join(failed)}. Check `btcli stake list --all` before "
            "retrying (a failed submission can still land); re-running "
            "`btcli stake remove --all` only touches what is still staked. A position "
            "that keeps failing can exit alone: `btcli stake remove --hotkey H --netuid N --all`."
        )


def stake_remove_command():
    """`stake remove`: the generated ``remove_stake`` command, plus the sweep.

    The single-position form is untouched — it calls the generated command —
    so it stays in sync with `tx remove-stake`.
    """
    single = intent_command("remove_stake")
    base = inspect.signature(single)

    def command(ctx: typer.Context, **kwargs: Any) -> None:
        exclude = _excluded_names(kwargs.pop("exclude", None))
        include_small = bool(kwargs.pop("include_small", False))
        if (
            kwargs.get("all_amount")
            and kwargs.get("hotkey_ss58") is None
            and kwargs.get("netuid") is None
        ):
            g.apply(ctx, kwargs, skip=_INTENT_FIELDS)
            sweep(ctx, kwargs, exclude, include_small)
            return
        if exclude or include_small:
            ctx_of(ctx).output.error(
                "`--exclude` and `--include-small` only apply to `stake remove --all` "
                "without `--hotkey` or `--netuid`"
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
                    help="Unstake the entire position. Without --hotkey and --netuid: "
                    "every position of every local wallet (see --exclude, --include-small).",
                )
            )
            params.append(param)
            params.extend(
                [
                    inspect.Parameter(
                        "exclude",
                        inspect.Parameter.KEYWORD_ONLY,
                        default=typer.Option(
                            None,
                            "--exclude",
                            help="With --all: wallets whose stake stays put "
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
                            help=f"With --all: also unstake positions worth under "
                            f"τ{DEFAULT_MIN_VALUE_TAO} (down to about one fee, "
                            f"τ{SMALL_MIN_VALUE_TAO}).",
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
        "exclude": Optional[list[str]],
        "include_small": bool,
    }
    command.__doc__ = (single.__doc__ or "") + _SWEEP_HELP
    return command
