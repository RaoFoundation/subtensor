"""`btcli bridge`: the canonical rails between Bittensor and other chains."""

from __future__ import annotations

import time
from decimal import Decimal, InvalidOperation
from typing import Optional

import typer

from ... import rails
from ..._generated import storage as st
from ..._generated.runtime_apis import RailsApi
from ...evm import rpc as evm_rpc
from ...intents._money import tusd_from_units
from ...result import chain_error_from_dispatch
from ...settings import guide_docs_url, query_docs_url
from ..context import AppContext, address_cli_name, ctx_of, ss58_param_help
from ..globals import evm_key_signed, with_globals, with_tx_globals
from ..tx import intent_command
from .evm._shared import (
    EVM_KEY_HELP,
    _key_info,
    _run_evm,
    _submit_evm_tx,
)

app = typer.Typer(
    no_args_is_help=True,
    help=(
        "The canonical rails: move value between Bittensor and other chains."
        "\n\nA stablecoin deposited on another chain becomes tUSD, TAO, a subnet's alpha "
        "token, a validator basket or service credits. Tokens sell back for the "
        "stablecoin."
        f"\n\nGuide: {guide_docs_url('rails')}"
    ),
)

SPOKE_OPTION = typer.Option(
    None, "--spoke", help="The other chain, by name. Needed only when several are known."
)
MANIFEST_OPTION = typer.Option(
    None,
    "--manifest",
    envvar="BT_RAILS_MANIFEST",
    help="A JSON file that lists spokes, as the local rig writes one.",
)
RECEIVE_HELP = (
    "What the order buys: tao (canonical TAO), alpha (a subnet's alpha token), basket (the "
    "token of a validator basket), credits (service credits), tusd or native-tao (at an "
    "account on Bittensor), or stable (the stablecoin, when selling a token)."
)
BASKET_HELP = "Id of the validator basket, with --receive basket."
COIN_HELP = "The stablecoin to pay with, by symbol: USDC or USDS. Defaults to the vault's first."
PAYOUT_COIN_HELP = (
    "With --receive stable: the stablecoin to be paid in, by symbol. Defaults to the coin "
    "that the recipient chose at the vault (`btcli bridge payout`)."
)
TOLERANCE_HELP = (
    "Maximum fall of what you receive below the current quote, as a fraction (0.05 = 5%)."
)


def _require_order_slot(app_ctx: AppContext, rpc: evm_rpc.EvmRpc, spoke: rails.Spoke) -> None:
    """Stops if the portal can take no order.

    The portal takes one only while it holds an order slot: Bittensor's promise to
    answer it. An order costs nothing on top of what it pays with: the protocol pays the
    transport.
    """
    slots = _run_evm(
        app_ctx,
        lambda: rails.decode_uint(
            rpc.eth_call({"to": spoke.portal, "data": rails.encode_order_slots()})
        ),
    )
    if slots == 0:
        app_ctx.output.error(
            f"{spoke.name} takes no order now: Bittensor has not set aside what it needs to "
            "answer one more. Nothing was taken. Try again in a moment; `btcli bridge list` "
            "shows the bridge's order slots."
        )
        raise typer.Exit(1)


def _require_deposit_fits(
    app_ctx: AppContext,
    rpc: evm_rpc.EvmRpc,
    spoke: rails.Spoke,
    dollars: int,
    destination: rails.Destination,
) -> None:
    """Stops if the portal would refuse a deposit of ``dollars`` (9 decimals).

    The portal keeps a copy of the limits of its chain and refuses a deposit that does
    not fit them, before the vault takes the funds.
    """
    least, most = _run_evm(
        app_ctx,
        lambda: rails.decode_deposit_bounds(
            rpc.eth_call({"to": spoke.portal, "data": rails.encode_deposit_bounds(destination)})
        ),
    )
    if least <= dollars <= most:
        return
    scale = Decimal(10) ** rails.HUB_DECIMALS
    if most == 0:
        app_ctx.output.error(
            f"{spoke.name} takes no deposit now: its portal is paused, not started, or holds "
            "no order slot. Nothing was taken. Try again in a moment."
        )
        raise typer.Exit(1)
    app_ctx.output.error(
        f"{spoke.name} takes a deposit of ${least / scale} to ${most / scale} "
        "for this now: the limits of the chain allow no other. "
        "Nothing was taken. The hourly rates refill over one hour; "
        f"`btcli bridge limits --bridge {spoke.bridge}` shows them."
    )
    raise typer.Exit(1)


def _spoke(app_ctx: AppContext, name: Optional[str], manifest: Optional[str]) -> rails.Spoke:
    try:
        return rails.load_spoke(name, manifest)
    except (ValueError, OSError, KeyError) as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(1)


def _spoke_rpc(app_ctx: AppContext, spoke: rails.Spoke) -> evm_rpc.EvmRpc:
    """The spoke's RPC, once it proves to serve the chain that the manifest names: an RPC
    of another chain would have the wallet sign there."""
    rpc = evm_rpc.EvmRpc(spoke.rpc_url)
    served = _run_evm(app_ctx, rpc.chain_id)
    if served != spoke.chain_id:
        app_ctx.output.error(
            f"The RPC {spoke.rpc_url} serves chain {served}, not {spoke.name}'s {spoke.chain_id}."
        )
        raise typer.Exit(1)
    return rpc


def _coin(app_ctx: AppContext, spoke: rails.Spoke, symbol: Optional[str]) -> rails.Coin:
    try:
        return spoke.coin(symbol)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(2)


def _units(app_ctx: AppContext, text: str, decimals: int, flag: str) -> int:
    """An amount a person typed, in units of ``decimals``."""
    try:
        units = Decimal(text) * 10**decimals
    except InvalidOperation:
        app_ctx.output.error(f"invalid value for `{flag}`: {text!r} is not a number")
        raise typer.Exit(2)
    if not units.is_finite():
        app_ctx.output.error(f"invalid value for `{flag}`: {text!r} is not a number")
        raise typer.Exit(2)
    if units <= 0 or units != units.to_integral_value():
        app_ctx.output.error(
            f"invalid value for `{flag}`: above 0, with at most {decimals} decimals"
        )
        raise typer.Exit(2)
    return int(units)


def _min_out(quote: int, rate_tolerance: float) -> int:
    """The least an order accepts: the quote less the tolerance, in exact integers. A
    float would lose the low digits of a large quote."""
    keep = 1_000_000 - round(Decimal(str(rate_tolerance)) * 1_000_000)
    return quote * int(keep) // 1_000_000


def _destination(
    app_ctx: AppContext,
    receive: str,
    *,
    own_address: str,
    netuid: Optional[int],
    to: Optional[str],
    service: Optional[str],
    beneficiary: Optional[str],
    account: Optional[str],
    basket: Optional[int] = None,
    payout_coin: int = 0,
) -> rails.Destination:
    kind = receive.strip().lower()
    try:
        if kind == "stable":
            return rails.to_stable(to or own_address, payout_coin)
        if kind == "tao":
            return rails.to_tao(to or own_address)
        if kind == "alpha":
            if netuid is None:
                raise ValueError("--receive alpha needs --netuid")
            return rails.to_alpha(netuid, to or own_address)
        if kind == "basket":
            if basket is None:
                raise ValueError("--receive basket needs --basket")
            return rails.to_basket(basket, to or own_address)
        if kind == "credits":
            if netuid is None or service is None:
                raise ValueError("--receive credits needs --netuid and --service")
            return rails.to_credits(
                netuid, app_ctx.resolve_address("hotkey_ss58", service), beneficiary or own_address
            )
        if kind in ("tusd", "native-tao"):
            ss58 = app_ctx.resolve_address("coldkey_ss58", account)
            return rails.to_native_tusd(ss58) if kind == "tusd" else rails.to_native_tao(ss58)
    except ValueError as error:
        app_ctx.output.error(str(error))
        raise typer.Exit(2)
    app_ctx.output.error(
        f"unknown --receive {receive!r}: one of tao, alpha, basket, credits, tusd, "
        "native-tao, stable"
    )
    raise typer.Exit(2)


def _require_beta_allowed(app_ctx: AppContext, payer: str) -> None:
    """Stops if the hub would refund every order of ``payer``.

    While the beta allowlist is on, the hub settles only the orders of the payers on it
    and refunds the others. Its quote does not apply the list, so it is read here.
    """

    async def _op(client):
        if not await client.query(st.Rails.BetaAllowlistEnabled):
            return True
        return await client.query(st.Rails.BetaAllowlist, [payer.lower()]) is not None

    if app_ctx.run(_op):
        return
    app_ctx.output.error(
        f"{payer} is not on the hub's beta allowlist: while the bridge is in its soft "
        "launch, the hub refunds every order of a payer not on it. Nothing was sent."
    )
    raise typer.Exit(1)


def _quote(app_ctx: AppContext, bridge: int, source, amount: int, destination) -> int:
    """What the hub would deliver for the order now. Exits if it would refund it."""

    async def _op(client):
        return await client.runtime(RailsApi.quote_order, [bridge, source, amount, destination.hub])

    quote = app_ctx.run(_op)
    if "Err" in quote:
        app_ctx.output.error(
            f"the hub would refund this order: {chain_error_from_dispatch(quote['Err'])}"
        )
        raise typer.Exit(1)
    return int(quote["Ok"])


def _sent(
    app_ctx: AppContext,
    spoke: rails.Spoke,
    rpc: evm_rpc.EvmRpc,
    result: Optional[dict],
    approval: Optional[dict] = None,
):
    """Reports the order a transaction sent, and how to follow it: in JSON, the one
    object of the command, with the approval that came before it, if any."""
    if result is None:
        return
    receipt = _run_evm(app_ctx, lambda: rpc.call("eth_getTransactionReceipt", [result["tx_hash"]]))
    nonce = rails.order_nonce(receipt, spoke.portal)
    if nonce is None:
        app_ctx.output.error("the transaction sent no order")
        raise typer.Exit(1)
    app_ctx.output.detail(
        "order sent",
        {
            "bridge": spoke.bridge,
            "order": nonce,
            "follow it": f"btcli bridge status --bridge {spoke.bridge} --order {nonce}",
        },
        {
            "bridge": spoke.bridge,
            "order": nonce,
            "tx_hash": result["tx_hash"],
            **({"approval_tx_hash": approval["tx_hash"]} if approval else {}),
        },
    )


@app.command("deposit")
@with_tx_globals
@evm_key_signed
def deposit(
    ctx: typer.Context,
    amount: str = typer.Option(..., "--amount", help="How much of the stablecoin to deposit."),
    receive: str = typer.Option(..., "--receive", help=RECEIVE_HELP),
    netuid: Optional[int] = typer.Option(None, "--netuid", help="Subnet of the token or credits."),
    basket: Optional[int] = typer.Option(None, "--basket", help=BASKET_HELP),
    to: Optional[str] = typer.Option(
        None, "--to", help="0x address that receives a token. Defaults to the EVM key's own."
    ),
    service: Optional[str] = typer.Option(
        None, "--service", help="Hotkey of the service the credits are spent at."
    ),
    beneficiary: Optional[str] = typer.Option(
        None, "--beneficiary", help="0x address the credits are for. Defaults to the EVM key's."
    ),
    account: Optional[str] = typer.Option(
        None,
        "--account",
        help="Account on Bittensor that receives tUSD or TAO. Defaults to the wallet's coldkey.",
    ),
    coin_symbol: Optional[str] = typer.Option(None, "--coin", help=COIN_HELP),
    rate_tolerance: float = typer.Option(
        0.05, "--rate-tolerance", min=0.0, max=0.5, help=TOLERANCE_HELP
    ),
    deadline_minutes: int = typer.Option(
        30,
        "--deadline-minutes",
        min=1,
        max=7 * 24 * 60,
        help="Minutes after which the hub refunds the order unsettled.",
    ),
    key: Optional[str] = typer.Option(None, "--evm-key", help=EVM_KEY_HELP),
    spoke_name: Optional[str] = SPOKE_OPTION,
    manifest: Optional[str] = MANIFEST_OPTION,
):
    """Deposit a stablecoin on another chain for an asset of the rails.

    Locks the stablecoin in the spoke's vault and sends an order to the hub on
    Bittensor, which settles it: tUSD is minted one for one, and trades through
    the canonical pool and the subnet's pool as the destination needs. If the
    hub cannot settle the order within its minimum and deadline, the vault
    returns the stablecoin. The first deposit also approves the vault to take
    the stablecoin, in a transaction of its own.

    The deposit costs nothing but the stablecoin and the gas of the
    transaction: the protocol pays to carry the order and its answer. With
    `--receive tusd` the hub keeps the chain's fee of the tUSD for the
    treasury of the rails (10 basis points unless root set another), as it
    does of an exit of tUSD to the stablecoin; the preview is net of it. A
    deposit must fit the limits of the chain (`btcli bridge limits`).

    With `--receive basket`, the TAO is staked on root at the basket's validator,
    and the token of the basket is minted (`btcli bridge baskets`).

    Credits are for an address on the spoke's chain: `--beneficiary`, or the
    EVM key's own. The service credits that address on that chain.
    """
    app_ctx = ctx_of(ctx)
    spoke = _spoke(app_ctx, spoke_name, manifest)
    rpc = _spoke_rpc(app_ctx, spoke)
    owner = _key_info(app_ctx, key).address
    coin = _coin(app_ctx, spoke, coin_symbol)
    units = _units(app_ctx, amount, coin.decimals, "--amount")
    dollars = coin.to_hub(units)
    destination = _destination(
        app_ctx,
        receive,
        own_address=owner,
        netuid=netuid,
        to=to,
        service=service,
        beneficiary=beneficiary,
        account=account,
        basket=basket,
    )
    _require_beta_allowed(app_ctx, owner)
    _require_order_slot(app_ctx, rpc, spoke)
    _require_deposit_fits(app_ctx, rpc, spoke, dollars, destination)
    quote = _quote(app_ctx, spoke.bridge, "Stable", dollars, destination)
    min_out = _min_out(quote, rate_tolerance)

    held = _run_evm(
        app_ctx,
        lambda: rails.decode_uint(
            rpc.eth_call({"to": coin.address, "data": rails.encode_balance_of(owner)})
        ),
    )
    if held < units:
        app_ctx.output.error(
            f"{owner} holds {Decimal(held) / 10**coin.decimals} {coin.symbol}, less than "
            f"{amount}. Nothing was sent."
        )
        raise typer.Exit(1)
    allowance = _run_evm(
        app_ctx,
        lambda: rails.decode_uint(
            rpc.eth_call({"to": coin.address, "data": rails.encode_allowance(owner, spoke.vault)})
        ),
    )
    if allowance < units and app_ctx.dry_run:
        # The deposit cannot be estimated before the vault may take the coin.
        app_ctx.output.detail(
            "deposit preview",
            {
                "pay": f"{amount} {coin.symbol}",
                "receive": f"~{tusd_from_units(quote)}",
                "minimum": tusd_from_units(min_out),
                "first": f"approve the vault to take {amount} {coin.symbol}, then deposit",
            },
            {"quote": quote, "min_out": min_out, "needs_approval": True},
        )
        return
    approval = None
    if 0 < allowance < units:
        # USDT and coins like it refuse to change one allowance to another that is not
        # zero: the old one goes to zero first.
        _submit_evm_tx(
            app_ctx,
            key,
            coin.address,
            data=rails.encode_approve(spoke.vault, 0),
            summary=f"reset the vault's allowance of {coin.symbol}",
            rpc_url=spoke.rpc_url,
            fee_unit="ETH",
            report=False,
        )
    if allowance < units:
        approval = _submit_evm_tx(
            app_ctx,
            key,
            coin.address,
            data=rails.encode_approve(spoke.vault, units),
            summary=f"approve the vault to take {amount} {coin.symbol}",
            rpc_url=spoke.rpc_url,
            fee_unit="ETH",
            report=False,
        )
    result = _submit_evm_tx(
        app_ctx,
        key,
        spoke.vault,
        data=rails.encode_deposit(
            coin.address, units, destination, min_out, int(time.time()) + deadline_minutes * 60
        ),
        summary=f"deposit {amount} {coin.symbol} for {receive}",
        rpc_url=spoke.rpc_url,
        fee_unit="ETH",
        preview_fields={
            "receive": f"~{tusd_from_units(quote)}",
            "minimum": tusd_from_units(min_out),
        },
        report=False,
    )
    _sent(app_ctx, spoke, rpc, result, approval)


@app.command("sell")
@with_tx_globals
@evm_key_signed
def sell(
    ctx: typer.Context,
    token: str = typer.Option(
        ...,
        "--token",
        help="What is sold: tao, alpha with --netuid, or basket with --basket.",
    ),
    amount: str = typer.Option(..., "--amount", help="How many tokens to sell."),
    netuid: Optional[int] = typer.Option(None, "--netuid", help="Subnet of the alpha token sold."),
    basket: Optional[int] = typer.Option(
        None, "--basket", help="Id of the validator basket whose token is sold."
    ),
    receive: str = typer.Option("stable", "--receive", help=RECEIVE_HELP),
    receive_netuid: Optional[int] = typer.Option(
        None, "--receive-netuid", help="Subnet of the token or credits bought."
    ),
    receive_basket: Optional[int] = typer.Option(
        None, "--receive-basket", help="Id of the validator basket bought."
    ),
    payout_symbol: Optional[str] = typer.Option(None, "--coin", help=PAYOUT_COIN_HELP),
    to: Optional[str] = typer.Option(
        None, "--to", help="0x address that receives. Defaults to the EVM key's own."
    ),
    service: Optional[str] = typer.Option(
        None, "--service", help="Hotkey of the service the credits are spent at."
    ),
    beneficiary: Optional[str] = typer.Option(
        None, "--beneficiary", help="0x address the credits are for. Defaults to the EVM key's."
    ),
    account: Optional[str] = typer.Option(
        None,
        "--account",
        help="Account on Bittensor that receives tUSD or TAO. Defaults to the wallet's coldkey.",
    ),
    rate_tolerance: float = typer.Option(
        0.05, "--rate-tolerance", min=0.0, max=0.5, help=TOLERANCE_HELP
    ),
    deadline_minutes: int = typer.Option(
        30,
        "--deadline-minutes",
        min=1,
        max=7 * 24 * 60,
        help="Minutes after which the hub refunds the order unsettled.",
    ),
    key: Optional[str] = typer.Option(None, "--evm-key", help=EVM_KEY_HELP),
    spoke_name: Optional[str] = SPOKE_OPTION,
    manifest: Optional[str] = MANIFEST_OPTION,
):
    """Sell canonical TAO, an alpha token or a basket token on another chain.

    Burns the tokens and sends an order to the hub on Bittensor, which pays
    the stablecoin from the spoke's vault by default. If the hub cannot settle
    the order within its minimum and deadline, the tokens are minted back.

    A basket token sells for the stablecoin, for canonical TAO, or for TAO or
    tUSD at an account on Bittensor (`--receive`).
    """
    app_ctx = ctx_of(ctx)
    spoke = _spoke(app_ctx, spoke_name, manifest)
    rpc = _spoke_rpc(app_ctx, spoke)
    owner = _key_info(app_ctx, key).address
    kind = token.strip().lower()
    if kind == "tao" and netuid is None and basket is None:
        source, lookup, what = "Tao", rails.encode_tao_token(), "canonical TAO has no token"
    elif kind == "alpha" and netuid is not None and basket is None:
        source, lookup = {"Alpha": netuid}, rails.encode_alpha_token(netuid)
        what = f"netuid {netuid} has no alpha token"
    elif kind == "basket" and basket is not None and netuid is None:
        source, lookup = {"Basket": basket}, rails.encode_basket_token(basket)
        what = f"basket {basket} has no token"
    else:
        app_ctx.output.error("--token is tao, alpha with --netuid, or basket with --basket")
        raise typer.Exit(2)
    contract = _run_evm(
        app_ctx,
        lambda: rails.decode_address(rpc.eth_call({"to": spoke.portal, "data": lookup})),
    )
    if int(contract, 16) == 0:
        app_ctx.output.error(f"{what} on {spoke.name}")
        raise typer.Exit(1)
    units = _units(app_ctx, amount, rails.HUB_DECIMALS, "--amount")
    payout_coin = 0 if payout_symbol is None else _coin(app_ctx, spoke, payout_symbol).number
    destination = _destination(
        app_ctx,
        receive,
        own_address=owner,
        netuid=receive_netuid,
        to=to,
        service=service,
        beneficiary=beneficiary,
        account=account,
        basket=receive_basket,
        payout_coin=payout_coin,
    )
    held = _run_evm(
        app_ctx,
        lambda: rails.decode_uint(
            rpc.eth_call({"to": contract, "data": rails.encode_balance_of(owner)})
        ),
    )
    if held < units:
        app_ctx.output.error(f"{owner} holds {held} units of the token, not {units}")
        raise typer.Exit(1)
    _require_beta_allowed(app_ctx, owner)
    _require_order_slot(app_ctx, rpc, spoke)
    quote = _quote(app_ctx, spoke.bridge, source, units, destination)
    min_out = _min_out(quote, rate_tolerance)
    result = _submit_evm_tx(
        app_ctx,
        key,
        contract,
        data=rails.encode_sell(
            units, destination, min_out, int(time.time()) + deadline_minutes * 60
        ),
        summary=f"sell {amount} of {kind} for {receive}",
        rpc_url=spoke.rpc_url,
        fee_unit="ETH",
        preview_fields={
            "receive": f"~{tusd_from_units(quote)}",
            "minimum": tusd_from_units(min_out),
        },
        report=False,
    )
    _sent(app_ctx, spoke, rpc, result)


@app.command(
    "status",
    help="Show what became of an order that a portal sent to the hub.\n\n"
    f"Docs: {query_docs_url('bridge_order')}",
)
@with_globals
def status(
    ctx: typer.Context,
    bridge: int = typer.Option(..., "--bridge", help="Id of the bridge: 8453 is Base."),
    order: int = typer.Option(..., "--order", help="The order's number at its portal."),
    spoke_name: Optional[str] = SPOKE_OPTION,
    manifest: Optional[str] = MANIFEST_OPTION,
):
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        return await client.read("bridge_order", bridge=bridge, nonce=order)

    record = app_ctx.run(_op)
    answers: list[dict] = []
    try:
        spoke = rails.load_spoke(spoke_name, manifest)
    except (ValueError, OSError, KeyError):
        spoke = None
    if spoke is not None and spoke.bridge == bridge:
        rpc = _spoke_rpc(app_ctx, spoke)
        answers = _find_answers(app_ctx, rpc, spoke, order)
        for answer in answers:
            # A credit to an AML-listed address logs `Credited` and pays nothing.
            receipt = _run_evm(
                app_ctx,
                lambda answer=answer: rpc.call("eth_getTransactionReceipt", [answer["tx_hash"]]),
            )
            answer["frozen"] = bool(receipt) and rails.frozen_in(
                receipt, spoke.portal, answer["nonce"]
            )
            if answer["asset"] != "stable" or answer["frozen"]:
                continue
            # A vault pays a large amount in parts: show what is still to come.
            read = {"to": spoke.portal, "data": rails.encode_owed(answer["to"])}
            answer["recipient_owed"] = _run_evm(
                app_ctx, lambda read=read: rails.decode_uint(rpc.eth_call(read))
            )
    record["delivered"] = answers
    on_hub = (
        _paid_on_hub(app_ctx, rpc, spoke, order)
        if spoke is not None
        and spoke.bridge == bridge
        and not answers
        and record["status"] == "settled"
        else None
    )
    record["paid_on_hub"] = on_hub
    paid = "; ".join(
        f"{tusd_from_units(a['amount'])} of {a['asset']}"
        + (f" {a['netuid']}" if a["netuid"] is not None else "")
        + (f" {a['basket']}" if a["basket"] is not None else "")
        + f" to {a['to']}"
        + (" (refund)" if a["refund"] else "")
        + (
            " (frozen, not paid: an AML oracle lists the recipient; only the portal's owner "
            "can release it)"
            if a.get("frozen")
            else ""
        )
        + (
            f" (the vault still owes this address ${tusd_from_units(a['recipient_owed'])}: "
            "`btcli bridge claim`)"
            if a.get("recipient_owed")
            else ""
        )
        for a in answers
    )
    app_ctx.output.detail(
        f"order {order} of bridge {bridge}",
        {
            "status": record["status"],
            "delivered by the hub": record["amount_out"] or "nothing",
            "reason": record["error"] or "none",
            "hub block": record["block"] or "none",
            "paid on the spoke": paid
            or (f"nothing: {on_hub} on Bittensor" if on_hub else None)
            or (
                # The spoke is read back only `_LOG_DEPTH` blocks: an older answer is out of
                # sight, not missing.
                (
                    "not found in the spoke's recent blocks: an older payment is out of sight"
                    if record["block"]
                    else "not yet"
                )
                if spoke is not None
                else "unknown: no spoke RPC to read the payment"
            ),
        },
        record,
    )


# Public endpoints serve logs for a few hundred blocks at a time.
_LOG_SPAN = 200
# How far back to look for the answer to an order: about five hours of Base.
_LOG_DEPTH = 9_000


def _scan_back(app_ctx: AppContext, rpc: evm_rpc.EvmRpc, make_filter, keep) -> list:
    """Walks the spoke's logs from the newest blocks back, in spans that public endpoints
    serve, and returns the first span's logs that ``keep`` leaves."""
    head = _run_evm(app_ctx, rpc.block_number)
    end = head
    while end > max(head - _LOG_DEPTH, 0):
        start = max(end - _LOG_SPAN + 1, 0)
        query = make_filter(start, end)
        logs = keep(_run_evm(app_ctx, lambda query=query: rpc.call("eth_getLogs", [query])))
        if logs:
            return logs
        end = start - 1
    return []


def _find_answers(
    app_ctx: AppContext, rpc: evm_rpc.EvmRpc, spoke: rails.Spoke, order: int
) -> list[dict]:
    """The portal's answers to ``order``, from the newest blocks back."""
    return _scan_back(
        app_ctx,
        rpc,
        lambda start, end: rails.credited_filter(spoke.portal, order, start, end),
        lambda logs: [a for a in map(rails.decode_credited, logs) if a["answers_order"]],
    )


def _paid_on_hub(
    app_ctx: AppContext, rpc: evm_rpc.EvmRpc, spoke: rails.Spoke, order: int
) -> Optional[str]:
    """What ``order`` delivered on Bittensor, if it asked for no answer on the spoke."""
    sent = _scan_back(
        app_ctx,
        rpc,
        lambda start, end: rails.order_sent_filter(spoke.portal, order, start, end),
        lambda logs: logs,
    )
    if not sent:
        return None
    return rails.PAID_ON_HUB.get(rails.order_destination_kind(sent[0]))


def _asset_label(record: dict) -> str:
    """An asset of the registry as text: `tao`, `alpha 64`, `basket 1`."""
    if record["netuid"] is not None:
        return f"alpha {record['netuid']}"
    if record.get("basket") is not None:
        return f"basket {record['basket']}"
    return record["asset"]


BRIDGE_VIEW_OPTION = typer.Option(
    None, "--bridge", help="Id of the bridge to show. Defaults to the first enabled."
)


@app.command(
    "baskets",
    help="List the validator baskets: each root validator's basket, what it takes on the "
    f"bridge, and what one token is worth.\n\nDocs: {query_docs_url('rails_baskets')}",
)
@with_globals
def baskets(ctx: typer.Context, bridge: Optional[int] = BRIDGE_VIEW_OPTION):
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        return await client.read("rails_baskets", bridge=bridge)

    records = app_ctx.run(_op)
    rows = [
        [
            r["basket"],
            r["symbol"],
            r["name"],
            f"{r['rate']:.6f}",
            r["held"],
            r["cap"],
            r["status"].replace("_", " "),
            ", ".join(
                (v["name"] or v["validator"][:8] + "…") + f" ({v['staked']})"
                for v in r["validators"]
            ),
        ]
        for r in records
    ]
    app_ctx.output.columns(
        "validator baskets",
        ["basket", "symbol", "name", "TAO per token", "held", "cap", "takes", "validator (staked)"],
        rows,
        records,
        right_align={0, 3, 4, 5},
    )


@app.command(
    "markets",
    help="List the subnets' alpha tokens on a bridge, what their markets take, and what one "
    f"token is worth.\n\nDocs: {query_docs_url('rails_markets')}",
)
@with_globals
def markets(ctx: typer.Context, bridge: Optional[int] = BRIDGE_VIEW_OPTION):
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        return await client.read("rails_markets", bridge=bridge)

    records = app_ctx.run(_op)
    rows = [
        [
            r["netuid"],
            r["symbol"],
            r["name"],
            "" if r["rate"] is None else f"{r['rate']:.6f}",
            r["status"].replace("_", " "),
            r["token"],
        ]
        for r in records
    ]
    app_ctx.output.columns(
        "subnet markets",
        ["netuid", "symbol", "name", "alpha per token", "takes", "token"],
        rows,
        records,
        right_align={0, 3},
    )


@app.command(
    "tokens",
    help="List the canonical tokens: which contract on which chain stands for which asset.\n\n"
    f"Docs: {query_docs_url('rails_tokens')}",
)
@with_globals
def tokens(ctx: typer.Context):
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        return await client.read("rails_tokens")

    records = app_ctx.run(_op)
    rows = [
        [
            r["bridge"],
            _asset_label(r),
            r["symbol"],
            r["name"],
            "" if r["rate"] is None else f"{r['rate']:.6f}",
            "" if r["supply"] is None else r["supply"],
            r["address"],
        ]
        for r in records
    ]
    app_ctx.output.columns(
        "canonical tokens",
        ["bridge", "asset", "symbol", "name", "worth of one token", "supply", "address"],
        rows,
        records,
        right_align={0, 4, 5},
    )


@app.command(
    "list",
    help="List the bridges that may mint tUSD, with their caps and what they have "
    f"outstanding.\n\nDocs: {query_docs_url('bridges')}",
)
@with_globals
def list_bridges(ctx: typer.Context):
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        return await client.read("bridges")

    records = app_ctx.run(_op)
    rows = [
        [
            r["bridge"],
            "on" if r["enabled"] else "off",
            r["stablecoin"],
            r["outstanding_tusd"],
            r["mint_cap_tusd"],
            str(r["tao_supply"]),
            r["next_order"],
            f"{r['order_slots']} / {r['max_order_slots']}",
            r["messages_waiting"],
            r["portal"],
        ]
        for r in records
    ]
    app_ctx.output.columns(
        "bridges",
        [
            "bridge",
            "status",
            "stablecoin",
            "outstanding",
            "cap",
            "canonical TAO",
            "orders",
            "order slots",
            "waiting",
            "portal",
        ],
        rows,
        records,
        right_align={0, 3, 4, 5, 6, 7, 8},
    )


@app.command(
    "limits",
    help="Show the limits on what the bridges of one chain carry, in dollars, and what "
    f"their hourly windows admit now.\n\nDocs: {query_docs_url('bridge_limits')}",
)
@with_globals
def limits(
    ctx: typer.Context,
    bridge: int = typer.Option(..., "--bridge", help="Id of a bridge of the chain: 8453 is Base."),
    netuid: Optional[int] = typer.Option(
        None, "--netuid", help="Also show the hourly rate of this subnet on the chain."
    ),
    basket: Optional[int] = typer.Option(
        None, "--basket", help="Also show what the windows of this validator basket admit now."
    ),
):
    app_ctx: AppContext = ctx_of(ctx)

    async def _op(client):
        return await client.read("bridge_limits", bridge=bridge, netuid=netuid, basket=basket)

    record = app_ctx.run(_op)
    fields = {
        "chain": record["chain"],
        "version": record["version"],
        "least of one deposit": f"${record['min_deposit']}",
        "most of one message": f"${record['per_message']}",
        "chain, each hour and way": f"${record['chain_hourly']}",
        "room now, in / out": f"${record['room_in']} / ${record['room_out']}",
        "each subnet, each hour and way": f"${record['netuid_hourly']}",
        "each basket, each hour and way": f"${record['basket_hourly']}",
        "most of one basket on the chain": f"${record['basket_cap']}",
        "escrow / cap": f"${record['escrow']} / ${record['escrow_cap']}",
    }
    if basket is not None:
        fields[f"basket {basket} room now, in / out"] = (
            f"${record['basket_room_in']} / ${record['basket_room_out']}"
        )
    if netuid is not None:
        own = " (its own)" if record["subnet_has_own_rate"] else ""
        fields[f"subnet {netuid}, each hour and way"] = f"${record['subnet_hourly']}{own}"
        fields[f"subnet {netuid} room now, in / out"] = (
            f"${record['subnet_room_in']} / ${record['subnet_room_out']}"
        )
    app_ctx.output.detail(f"limits of the chain of bridge {bridge}", fields, record)


@app.command(
    "balance",
    help=f"Show the tUSD an account holds.\n\nDocs: {query_docs_url('tusd_balance')}",
)
@with_globals
def balance(
    ctx: typer.Context,
    coldkey_ss58: Optional[str] = typer.Option(
        None,
        address_cli_name("coldkey_ss58"),
        help=f"Account holding the tUSD. {ss58_param_help('coldkey_ss58')}",
    ),
):
    app_ctx: AppContext = ctx_of(ctx)
    coldkey = app_ctx.resolve_address("coldkey_ss58", coldkey_ss58)

    async def _op(client):
        return await client.read("tusd_balance", coldkey_ss58=coldkey)

    held = app_ctx.run(_op)
    app_ctx.output.detail(
        None, {"account": coldkey, "tUSD": held}, {"account": coldkey, "tusd": held}
    )


@app.command("claim")
@with_tx_globals
@evm_key_signed
def claim(
    ctx: typer.Context,
    to: Optional[str] = typer.Option(
        None, "--to", help="The address that is owed. Defaults to the EVM key's address."
    ),
    coin_number: Optional[int] = typer.Option(
        None,
        "--coin-number",
        min=0,
        max=65535,
        help="Also collect what is owed under this coin number: the `netuid` of the "
        "portal's `Credited` event. Needed only when this command says so.",
    ),
    key: Optional[str] = typer.Option(None, "--evm-key", help=EVM_KEY_HELP),
    spoke_name: Optional[str] = SPOKE_OPTION,
    manifest: Optional[str] = MANIFEST_OPTION,
):
    """Collect the stablecoin that a vault still owes an address.

    A vault releases a limited amount of the stablecoin in a period of time. A
    payment larger than what is left of that amount arrives in parts: the
    first part with the hub's answer, and the rest when somebody asks again
    after the allowance refilled. This asks, for each coin that something is
    owed in. The stablecoin goes to the address that is owed, whoever calls.
    The EVM key pays the gas on the spoke.

    An older portal can keep a debt under a number that names none of the
    vault's coins, if the order carried such a number. This says how much is
    owed so, and `--coin-number` collects it.
    """
    app_ctx = ctx_of(ctx)
    spoke = _spoke(app_ctx, spoke_name, manifest)
    rpc = _spoke_rpc(app_ctx, spoke)
    owner = to or _key_info(app_ctx, key).address
    scale = Decimal(10) ** rails.HUB_DECIMALS

    def owed_in(coin: int) -> int:
        read = {"to": spoke.portal, "data": rails.encode_owed_in(owner, coin)}
        return _run_evm(app_ctx, lambda: rails.decode_uint(rpc.eth_call(read)))

    def owed_in_all() -> int:
        read = {"to": spoke.portal, "data": rails.encode_owed(owner)}
        return _run_evm(app_ctx, lambda: rails.decode_uint(rpc.eth_call(read)))

    # 0 is the coin that the address chose at the vault; 1.. the vault's coins.
    symbols = {0: "its chosen coin", **{coin.number: coin.symbol for coin in spoke.coins}}
    if coin_number is not None:
        # The vault pays a number that names none of its coins in the address's choice.
        symbols.setdefault(coin_number, f"its chosen coin (number {coin_number})")
    before = {number: owed_in(number) for number in symbols}
    # What the portal keeps under a number that is none of these.
    other = max(0, owed_in_all() - sum(before.values()))
    total = sum(before.values()) + other
    # A claim for a listed address pays nothing: the portal freezes the debt, and only its
    # owner can release it. Its debt leaves `owedIn` then, so it must not read as paid.
    listed = _run_evm(
        app_ctx,
        lambda: rails.decode_uint(
            rpc.eth_call({"to": spoke.portal, "data": rails.encode_is_sanctioned(owner)})
        ),
    )
    if listed and total:
        app_ctx.output.detail(
            None,
            {
                "address": owner,
                "paid": "$0",
                "frozen": f"${total / scale}: an AML oracle lists the address; "
                "a claim would freeze it, and only the portal's owner can release it",
            },
            {"address": owner, "paid": 0, "frozen": total, "tx_hashes": []},
        )
        return
    hashes = []
    for number, owed in before.items():
        if owed == 0:
            continue
        result = _submit_evm_tx(
            app_ctx,
            key,
            spoke.portal,
            data=rails.encode_claim(owner, number),
            summary=f"collect ${owed / scale} that the vault owes {owner} in {symbols[number]}",
            rpc_url=spoke.rpc_url,
            fee_unit="ETH",
            report=False,
        )
        if result is not None:
            hashes.append(result["tx_hash"])
    left = sum(owed_in(number) for number in before) + other if hashes else total
    rows = {
        "address": owner,
        "paid": f"${(total - left) / scale}",
        "still owed": f"${left / scale}",
    }
    if other:
        rows["other numbers"] = (
            f"${other / scale} of it is kept under a number that names none of the vault's "
            "coins. Collect it with `--coin-number` and the `netuid` of the portal's "
            f"`Credited` event for the address (portal {spoke.portal})"
        )
    app_ctx.output.detail(
        None,
        rows,
        {
            "address": owner,
            "paid": total - left,
            "owed": left,
            "other_numbers": other,
            "tx_hashes": hashes,
        },
    )


@app.command("payout")
@with_tx_globals
@evm_key_signed
def payout(
    ctx: typer.Context,
    coin_symbol: Optional[str] = typer.Option(
        None, "--coin", help="Set the stablecoin to be paid in, by symbol. Omit to show it."
    ),
    key: Optional[str] = typer.Option(None, "--evm-key", help=EVM_KEY_HELP),
    spoke_name: Optional[str] = SPOKE_OPTION,
    manifest: Optional[str] = MANIFEST_OPTION,
):
    """Show or set the stablecoin that the vault pays the EVM key's address in.

    A sale or a refund that names no coin is paid in this one. Until the
    address sets one, it is the vault's first coin.
    """
    app_ctx = ctx_of(ctx)
    spoke = _spoke(app_ctx, spoke_name, manifest)
    rpc = _spoke_rpc(app_ctx, spoke)
    owner = _key_info(app_ctx, key).address
    if coin_symbol is not None:
        coin = _coin(app_ctx, spoke, coin_symbol)
        result = _submit_evm_tx(
            app_ctx,
            key,
            spoke.vault,
            data=rails.encode_set_payout_token(coin.address),
            summary=f"be paid in {coin.symbol} on {spoke.name}",
            rpc_url=spoke.rpc_url,
            fee_unit="ETH",
            report=False,
        )
        if result is None:
            return
    read = {"to": spoke.vault, "data": rails.encode_payout_of(owner)}
    address = _run_evm(app_ctx, lambda: rails.decode_address(rpc.eth_call(read)))
    chosen = spoke.coin_at(address)
    symbol = chosen.symbol if chosen else address
    app_ctx.output.detail(
        None, {"address": owner, "paid in": symbol}, {"address": owner, "coin": symbol}
    )


# The hub's calls are the generated intent commands (`tx bridge-out` etc.), mounted here
# so both spellings stay in sync.
for _alias, _op in (("exit", "bridge_out"), ("transfer", "transfer_tusd")):
    app.command(_alias)(intent_command(_op))
