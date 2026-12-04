"""The pilot from a payer's side: real USDC through the rails, a dollar or two at a time.

    pilot.sh seed --key-file KEY                  # the pool's first liquidity
    pilot.sh smoke --key-file KEY                 # every path, with small amounts
    pilot.sh smoke --key-file KEY --only credits  # one path

`KEY` is a file with the private key of an account on Base that holds USDC, and some ETH
for the gas of its own transactions. The script approves the vault for the amount of
each deposit, and no more.

`seed` deposits the pool's first liquidity: USDC that becomes tUSD at the account of
root on the hub. Root then puts it into the pool with TAO (`pilot.sh pool` on the
services' machine).

`run` sends an order down each path of the rails, waits for the hub to settle it, and
checks what came back to Base:

- `tusd`: USDC becomes tUSD at the account of root on the hub: a mint. The way back is
  that account's call on the hub: `pilot.sh redeem` on the services' machine;
- `alpha`: USDC -> tUSD -> TAO -> the alpha of a subnet, as a token on Base, and the token
  back to USDC;
- `credits`: USDC -> tUSD -> TAO -> alpha -> credits at a service: the whole path. The hub
  prices credits by the pool's average price, so this settles only when the pool is an
  hour old. Before that the hub refunds the order, and the step says so;
- `basket`: USDC -> the token of the validator basket, and the token back to USDC;
- `refund`: an order that asks for more than the hub can deliver. The hub undoes it, and
  the payer gets back exactly what it paid.

It reads `base.json` in the pilot's directory of state: the addresses that `base.py`
wrote. It reaches the hub at the endpoint of `[site] hub_rpc` in pilot.toml. `pilot.sh`
runs it in the SDK's Python environment.
"""

from __future__ import annotations

import argparse
import asyncio
import time
from pathlib import Path

from common import DOLLAR, ETHER, HOME, USDC, Chain, client, die, load, open_spoke, read_key, say
from common import settings as load_settings
from eth_account.signers.local import LocalAccount
from spoke import Spoke

import bittensor as bt
from bittensor import rails
from bittensor.keyfiles import Keypair
from bittensor.result import chain_error_from_dispatch

# An amount that no order delivers: an order with this minimum is refunded.
IMPOSSIBLE = 10**15
STEPS = ("tusd", "alpha", "credits", "basket", "refund")


class Payer:
    """An account on Base, and the two chains as it sees them."""

    def __init__(self, cfg: dict, base: dict, account: LocalAccount, rpc: str, chain: bt.Client):
        self.cfg, self.base, self.account, self.chain = cfg, base, account, chain
        self.address = account.address
        self.evm = Chain(rpc)
        self.spoke: Spoke = open_spoke(base, rpc)
        self.bridge = cfg["hub"]["bridge"]["id"]

    def usdc(self) -> int:
        return self.spoke.balance(self.base["stable"], self.address)

    def deposit(self, dollars: float, destination: rails.Destination, min_out: int = 0):
        """Locks `dollars` of USDC in the vault for `destination`. Returns the order's
        number and the block before it."""
        amount = int(dollars * USDC)
        least, most = self.spoke.deposit_bounds(destination)
        if most < least:
            die(
                "the portal takes no deposit for this now: it is paused, or its hourly "
                "limits are used up. They refill over an hour"
            )
        if not least <= amount <= most:
            die(
                f"the portal takes a deposit of {least / USDC:g} to {most / USDC:g} USDC for "
                f"this now, not {dollars:g}. Its hourly limits refill over an hour"
            )
        if self.usdc() < amount:
            die(f"{self.address} holds {self.usdc() / USDC:g} USDC, and this needs {dollars:g}")
        block = self.evm.block()
        self.evm.send(
            self.account, self.base["stable"], rails.encode_approve(self.base["vault"], amount)
        )
        deadline = self.evm.time() + 3_600
        receipt = self.evm.send(
            self.account,
            self.base["vault"],
            rails.encode_deposit(amount, destination, min_out, deadline),
        )
        return self.sent(receipt), block

    def sell(self, token: str, amount: int, destination: rails.Destination, min_out: int = 0):
        """Burns `amount` of a canonical token for `destination`."""
        block = self.evm.block()
        deadline = self.evm.time() + 3_600
        receipt = self.evm.send(
            self.account, token, rails.encode_sell(amount, destination, min_out, deadline)
        )
        return self.sent(receipt), block

    def sent(self, receipt: dict) -> int:
        nonce = rails.order_nonce(receipt, self.base["portal"])
        if nonce is None:
            die("the transaction sent no order")
        return nonce

    async def outcome(self, order: int) -> dict:
        """What the hub did with `order`, once it has taken it."""
        deadline = time.monotonic() + 1_200
        while True:
            receipt = await self.chain.query(bt.storage.Rails.Receipts, [self.bridge, order])
            if receipt is not None:
                return receipt["outcome"]
            if time.monotonic() > deadline:
                die(f"the hub did not take order {order} in 20 minutes: are the services up?")
            await asyncio.sleep(6)

    async def answer(self, order: int, block: int) -> dict:
        """The portal's payment in answer to `order`, once it has arrived on Base."""
        deadline = time.monotonic() + 1_200
        while True:
            answers = self.spoke.answers(order, block)
            if answers:
                return answers[0]
            if time.monotonic() > deadline:
                die(f"the hub's answer to order {order} did not arrive in 20 minutes")
            await asyncio.sleep(6)

    async def settled(self, order: int, block: int) -> int:
        """Waits for the hub to settle `order` and for its answer on Base. Returns what the
        order delivered."""
        outcome = await self.outcome(order)
        if "Settled" not in outcome:
            die(f"the hub did not settle order {order}: {explain(outcome)}")
        await self.answer(order, block)
        return int(outcome["Settled"]["amount_out"])


def explain(outcome: dict) -> str:
    if "Refunded" in outcome:
        error = chain_error_from_dispatch(outcome["Refunded"]["error"])
        return f"refunded, {error.name or error.message}"
    return str(outcome)


async def round_trip(payer: Payer, what: str, token: str, destination, dollars: float) -> None:
    """Buys a canonical token with USDC, and sells all of it back."""
    held, paid = payer.spoke.balance(token, payer.address), payer.usdc()
    order, block = payer.deposit(dollars, destination)
    amount = await payer.settled(order, block)
    bought = payer.spoke.balance(token, payer.address) - held
    if bought != amount:
        die(f"order {order} settled for {amount}, and {bought} arrived on Base")
    symbol = payer.spoke.symbol(token)
    say(f"{what}: order {order}, {dollars:g} USDC -> {bought / DOLLAR:.6f} {symbol} on Base")
    order, block = payer.sell(token, bought, rails.to_stable(payer.address))
    back = await payer.settled(order, block)
    # The vault releases at a limited rate: what it could not release yet is owed.
    owed = rails.decode_uint(
        payer.spoke.rpc.eth_call(
            {"to": payer.base["portal"], "data": rails.encode_owed(payer.address)}
        )
    )
    arrived = payer.usdc() - (paid - int(dollars * USDC))
    if arrived + owed < back // (DOLLAR // USDC):
        die(f"order {order} settled for {back / DOLLAR:g} USDC, and {arrived / USDC:g} arrived")
    say(
        f"{what}: order {order}, all of it sold -> {back / DOLLAR:.4f} USDC"
        + (f", of which the vault still owes {owed / USDC:g}" if owed else "")
    )


async def alpha(payer: Payer, dollars: float) -> None:
    netuid = payer.cfg["hub"]["markets"]["netuids"][0]
    token = payer.spoke.alpha_token(netuid)
    if not int(token, 16):
        die(f"subnet {netuid} has no token on Base yet: `pilot.sh connect`")
    await round_trip(
        payer,
        f"the alpha of subnet {netuid}",
        token,
        rails.to_alpha(netuid, payer.address),
        dollars,
    )


async def basket(payer: Payer, dollars: float) -> None:
    number = payer.cfg["hub"]["basket"]["id"]
    token = payer.spoke.basket_token(number)
    if not int(token, 16):
        die(f"basket {number} has no token on Base yet: `pilot.sh connect`")
    await round_trip(
        payer, f"basket {number}", token, rails.to_basket(number, payer.address), dollars
    )


async def buy_credits(payer: Payer, dollars: float) -> None:
    """The whole path: USDC -> tUSD -> TAO -> alpha -> credits at a service."""
    netuid = payer.cfg["hub"]["markets"]["netuids"][-1]
    storage = bt.storage.SubtensorModule
    service = await payer.chain.query(storage.SubnetOwnerHotkey, [netuid])
    key = {"Evm": {"chain_id": payer.cfg["base"]["chain_id"], "address": payer.address.lower()}}
    spent = storage.GammaSpentByPayer
    before = int(await payer.chain.query(spent, [netuid, service, key]) or 0)
    order, block = payer.deposit(dollars, rails.to_credits(netuid, service, payer.address))
    outcome = await payer.outcome(order)
    if "Refunded" in outcome:
        reason = explain(outcome)
        await payer.answer(order, block)
        period = int(await payer.chain.constant(bt.constants.CanonicalPool.TwapPeriod))
        hint = (
            f". The pool prices credits by its average over {period} blocks: try again when "
            "the pool is that old"
            if "TwapUnavailable" in reason
            else ""
        )
        say(f"credits: order {order} was {reason}, and the USDC came back{hint}")
        return
    if "Settled" not in outcome:
        die(f"the hub did not settle order {order}: {outcome}")
    gamma = int(outcome["Settled"]["amount_out"])
    after = int(await payer.chain.query(spent, [netuid, service, key]) or 0)
    if after - before != gamma:
        die(f"order {order} settled for {gamma} credits, and the hub counts {after - before}")
    say(
        f"credits: order {order}, {dollars:g} USDC -> tUSD -> TAO -> alpha -> "
        f"{gamma / DOLLAR:.4f} credits at the service of subnet {netuid}, for {payer.address}"
    )


async def tusd(payer: Payer, dollars: float) -> None:
    """A mint: USDC on Base becomes as much tUSD at an account on the hub."""
    provider = Keypair.create_from_uri(payer.cfg["hub"]["sudo"]).ss58_address
    balance = bt.storage.Tusd.Balances
    before = int(await payer.chain.query(balance, [provider]) or 0)
    order, _ = payer.deposit(dollars, rails.to_native_tusd(provider))
    outcome = await payer.outcome(order)
    if "Settled" not in outcome:
        die(f"the hub did not settle order {order}: {explain(outcome)}")
    minted = int(await payer.chain.query(balance, [provider]) or 0) - before
    if minted != int(dollars * DOLLAR):
        die(f"order {order} locked {dollars:g} USDC, and the hub minted {minted / DOLLAR:g} tUSD")
    say(
        f"tUSD: order {order}, {dollars:g} USDC -> {dollars:g} tUSD at root's account on the "
        f"hub. To turn it back into USDC, on the services' machine: "
        f"`pilot.sh redeem {payer.address} {dollars:g}`"
    )


async def refund(payer: Payer, dollars: float) -> None:
    """An order below its minimum: the hub undoes it, and the payer gets all of it back."""
    before = payer.usdc()
    order, block = payer.deposit(dollars, rails.to_tao(payer.address), min_out=IMPOSSIBLE)
    outcome = await payer.outcome(order)
    if "Refunded" not in outcome:
        die(f"the hub did not refund order {order}: {outcome}")
    credit = await payer.answer(order, block)
    if not credit["refund"] or payer.usdc() != before:
        die(f"order {order} was refunded, and the payer holds {payer.usdc() - before} more USDC")
    say(f"refund: order {order} asked for more than the hub delivers ({explain(outcome)}): "
        f"all {dollars:g} USDC came back")  # fmt: skip


async def seed(payer: Payer) -> None:
    """The pool's first liquidity crosses the bridge: deposits for root's account."""
    cfg = payer.cfg
    provider = Keypair.create_from_uri(cfg["hub"]["sudo"]).ss58_address
    wanted, each = cfg["hub"]["pool"]["seed"], cfg["hub"]["limits"]["per_message"]
    balance = bt.storage.Tusd.Balances
    held = int(await payer.chain.query(balance, [provider]) or 0)
    while held < wanted * DOLLAR:
        dollars = min(each, wanted - held // DOLLAR)
        order, _ = payer.deposit(dollars, rails.to_native_tusd(provider))
        outcome = await payer.outcome(order)
        if "Settled" not in outcome:
            die(f"the hub did not settle order {order}: {explain(outcome)}")
        held = int(await payer.chain.query(balance, [provider]) or 0)
        say(f"order {order}: {dollars:g} USDC is {dollars:g} tUSD at root's account {provider}")
    say(
        f"root's account holds {held / DOLLAR:g} tUSD: now `pilot.sh pool` on the services' machine"
    )


async def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("command", choices=("seed", "run"))
    parser.add_argument("--key-file", type=Path, required=True, help="The payer's key.")
    parser.add_argument("--amount", type=float, default=2.0, help="Dollars for each order.")
    parser.add_argument("--only", nargs="+", choices=STEPS, default=list(STEPS))
    parser.add_argument("--rpc-url", help="An RPC of Base. Default: the first of pilot.toml.")
    parser.add_argument("--hub", help="The hub's endpoint. Default: `[site] hub_rpc`.")
    arguments = parser.parse_args()

    cfg = load_settings()
    if not (HOME / "base.json").exists():
        die(f"no base.json in {HOME}: copy it from the machine that deployed the side of Base")
    account = read_key(arguments.key_file)
    rpc = arguments.rpc_url or cfg["base"]["rpc"][0]
    async with client(arguments.hub or cfg["site"]["hub_rpc"]) as chain:
        payer = Payer(cfg, load(HOME / "base.json"), account, rpc, chain)
        say(
            f"the payer {payer.address} holds {payer.usdc() / USDC:,.2f} USDC and "
            f"{payer.evm.balance(payer.address) / ETHER:.6f} ETH on {cfg['base']['title']}"
        )
        if arguments.command == "seed":
            await seed(payer)
            return
        steps = {
            "tusd": tusd,
            "alpha": alpha,
            "credits": buy_credits,
            "basket": basket,
            "refund": refund,
        }
        for name in arguments.only:
            await steps[name](payer, 1.0 if name == "refund" else arguments.amount)
        say("the smoke test passed")


if __name__ == "__main__":
    asyncio.run(main())
