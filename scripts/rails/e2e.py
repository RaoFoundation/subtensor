"""The rails, end to end, against the local rig.

A person on the spoke holds only the stablecoin and a wallet. This script does what that
person does and checks what the two chains say after each step:

1. buy a subnet's alpha token: deposit -> stake -> the token is in the wallet;
2. sell it: the stake is released -> the stablecoin is back;
3. buy and sell canonical TAO;
4. buy service credits: one deposit becomes credit at the service in one step on
   Bittensor. The gamma is burned at the service for the payer, which is the address on
   the spoke's chain, and the gateway emits the event that the service watches;
5. an order that cannot meet its minimum returns in full, in the stablecoin;
6. a holder of TAO on Bittensor leaves through the bridge;
7. who paid for the messages: the protocol. The portal paid the transport for each order
   from the coin that the protocol keeps at it, the spoke's account on the hub paid
   exactly what the transport charged for each of the hub's messages, and a payer paid
   nothing but what its order paid with;
8. the transport charges more than the hub pays for a message: orders still settle, and
   their answers are deferred. A newer one leaves first, when its receiver pays the
   difference. The older one leaves by itself when the hub may pay the difference from
   what the spoke's account can spare;
9. the hub's answers do not leave, so the order limit that they carry does not reach the
   portal: when the portal has used its last slot it takes no order, and the payer keeps
   the funds. The slots come back with the answers;
10. the portal cannot carry out two of the hub's payments, so the order limit that they
    carry does not arrive, and the hub counts all the portal's slots as out. The keeper
    has the hub send the limit again, as anyone can: the portal holds all its slots. The
    payments arrive later, and give the portal no slot twice;
11. the gateway cannot hand a message to the transport: the keeper raises an alert, and
    when the message has been at the head of its queue for long enough the keeper defers
    it on the hub, as anyone can. The message leaves when the gateway can send it;
12. the limits of the spoke's chain: the portal refuses a deposit that is too small or
    too large before it takes the stablecoin; the hub's root lowers a limit and the
    portal has the new one when the hub's message arrives; the portal's ceiling holds
    against a limit that the hub raises above it; an hourly rate fills and refills;
13. a contract wallet pays: its deposit becomes credit for the wallet on the spoke's
    chain, a refund returns to the wallet, and the service verifies the wallet's requests
    by asking the wallet on the spoke (ERC-1271), a key's without a chain, and those of
    a wallet that is not deployed yet through its factory (EIP-6492);
14. a validator basket: a deposit buys its token, and the TAO is staked on the root
    network at the basket's validators by their weights. Anyone claims what the stake
    earned. The token sells for the stablecoin and for canonical TAO, and a sale below
    its minimum returns the tokens.

It ends with the invariants that hold between the chains at any time.
"""

from __future__ import annotations

import asyncio
import sys
import time
from dataclasses import dataclass, replace

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_account import Account
from eth_account.messages import encode_defunct
from eth_utils import keccak
from rig import (
    DEPLOYMENTS,
    FIRST_LIMITS,
    GUARDIAN_KEY,
    HUB_RPC,
    MESSAGE_CEILING,
    MESSAGE_RESERVE,
    ORDER_SLOTS,
    RESERVE_ACCOUNT,
    SPOKE_BRIDGE,
    SPOKE_CHAIN,
    SPOKE_CHAIN_ID,
    SPOKE_DOMAIN,
    TRANSPORT_FEE,
    UNIT,
    USDC,
    USER,
    USER_KEY,
    VALIDATORS,
    Spoke,
    calldata,
    client,
    dev_wallet,
    index_hotkey,
    load_json,
    manifest,
    mirror,
    portal_limits,
    send,
    set_limits,
    setting,
    submit,
    timelocked,
    vault_account,
    wait_for,
)

import bittensor as bt
from bittensor import http_auth, http_auth_evm, rails
from bittensor.evm.addresses import ss58_to_pubkey
from bittensor.evm.rpc import EvmRpc, EvmRpcError

CREDITS_PURCHASED = keccak(text="CreditsPurchased(address,uint16,bytes32,uint32,uint64,uint64)")
# The Rails precompile on Bittensor's EVM.
RAILS_PRECOMPILE = "0x0000000000000000000000000000000000000815"
# One unit of the stablecoin in the hub's 9 decimals.
STABLE_SCALE = UNIT // USDC
# The EVM counts TAO with 18 decimals, the hub with 9.
WEI_PER_RAO = 10**9
# An address that the rig's stablecoin blocks for a while, as an issuer's blocklist does.
BLOCKED = "0x00000000000000000000000000000000000B10C7"


def show(step: str, detail: str = "") -> None:
    print(f"[e2e] {step}" + (f": {detail}" if detail else ""), flush=True)


def units(amount: int, decimals: int = 9) -> str:
    return f"{amount / 10**decimals:,.6f}".rstrip("0").rstrip(".")


@dataclass(frozen=True)
class Transport:
    """What pays for the hub's messages to the spoke at one moment, in rao."""

    # What the spoke's account on the hub can pay the transport.
    budget: int
    # The TAO of the gateway account. The hub hands it what it pays the transport.
    gateway: int
    # How many messages for the spoke the gateway has handed to the transport.
    sent: int
    # The numbers of the spoke's deferred messages: they left the line, and not the hub.
    deferred: tuple[int, ...]


class Rig:
    """The two chains, as the e2e sees them."""

    def __init__(self, chain: bt.Client):
        facts = manifest()
        (addresses,) = facts["spokes"].values()
        self.chain = chain
        self.spoke = Spoke(addresses)
        self.hub_evm = EvmRpc(HUB_RPC)
        self.gateway = facts["hub"]["gateway"]
        self.markets = facts["markets"]
        (self.basket,) = facts["baskets"]
        self.helpers = facts["helpers"]

    async def answer(self, order: int) -> dict:
        """The portal's payment in answer to `order`, once it arrives."""

        async def arrived():
            return self.spoke.answers(order)

        (answer,) = await wait_for(f"the answer to order {order}", arrived)
        return answer

    async def receipt(self, order: int) -> dict:
        """What the hub did with `order`."""

        async def disposed():
            record = await self.chain.rails.bridge_order(SPOKE_BRIDGE, order)
            return record if record["status"] != "pending" else None

        return await wait_for(f"the hub to take order {order}", disposed)

    async def transport(self) -> Transport:
        """What pays for the hub's messages to the spoke, now."""
        budget = await self.chain.runtime(bt.runtime_api.RailsApi.message_budget, [SPOKE_BRIDGE])
        (bridge,) = [b for b in await self.chain.rails.bridges() if b["bridge"] == SPOKE_BRIDGE]
        deferred = tuple(bridge["messages_deferred"])
        # Every message below the head of the line left the hub, or is deferred.
        head = int(await self.chain.query(bt.storage.Rails.NextOutbound, [SPOKE_BRIDGE]) or 0)
        return Transport(
            budget=int(budget),
            gateway=(await self.chain.balances.balance(mirror(self.gateway))).rao,
            sent=head - len(deferred),
            deferred=deferred,
        )

    async def staked(self, netuid: int) -> int:
        """The alpha the hub's vault of `netuid` has staked through the index hotkey."""
        stake = await self.chain.staking.stake(vault_account(netuid), index_hotkey(netuid), netuid)
        return stake.rao

    def credits_events(self, order: int) -> list[dict]:
        """The gateway's `CreditsPurchased` events for `order` of this rig's spoke."""
        logs = self.hub_evm.call(
            "eth_getLogs",
            [
                {
                    "address": self.gateway,
                    "fromBlock": "0x0",
                    "toBlock": "latest",
                    "topics": ["0x" + CREDITS_PURCHASED.hex()],
                }
            ],
        )
        events = []
        for log in logs:
            origin, nonce, gamma = abi_decode(
                ["uint32", "uint64", "uint64"], bytes.fromhex(log["data"][2:])
            )
            if origin == SPOKE_DOMAIN and nonce == order:
                events.append(
                    {
                        "beneficiary": rails.decode_address(log["topics"][1]),
                        "netuid": int(log["topics"][2], 16),
                        "service": log["topics"][3],
                        "gamma": gamma,
                    }
                )
        return events

    def credits_of(
        self, netuid: int, service: str, address: str, chain_id: int = SPOKE_CHAIN_ID
    ) -> int:
        """The precompile's running total of gamma spent at `service` for the payer that
        `address` is on the chain `chain_id`: by default the spoke's."""
        data = keccak(text="creditsOf(uint16,bytes32,uint64,address)")[:4] + abi_encode(
            ["uint16", "bytes32", "uint64", "address"],
            [netuid, bytes.fromhex(ss58_to_pubkey(service)[2:]), chain_id, address],
        )
        return rails.decode_uint(
            self.hub_evm.eth_call({"to": RAILS_PRECOMPILE, "data": "0x" + data.hex()})
        )


async def buy_and_sell_alpha(rig: Rig, market: dict) -> None:
    spoke, netuid, token = rig.spoke, market["netuid"], market["token"]
    paid = 100 * USDC
    stable_before = spoke.balance(spoke.stable, USER)
    held_before = spoke.balance(token, USER)
    staked_before = await rig.staked(netuid)

    order = spoke.deposit(USER_KEY, paid, rails.to_alpha(netuid, USER))
    answer = await rig.answer(order)
    assert not answer["refund"], f"the hub refunded the purchase: {await rig.receipt(order)}"
    assert answer["asset"] == "alpha" and answer["netuid"] == netuid
    held = spoke.balance(token, USER) - held_before
    assert held == answer["amount"] > 0, "the token is not in the wallet"
    worth = spoke.convert_to_assets(token, held)
    staked = await rig.staked(netuid) - staked_before
    # The token is a share of the vault's stake: it is worth what was staked for it. The
    # stake has earned since, and on a localnet it earns by the second.
    assert 0 < worth <= staked <= worth + worth // 5, (worth, staked)
    show(
        f"bought {market['name']}",
        f"{units(paid, 6)} USDC -> {units(held)} {spoke.symbol(token)}, "
        f"worth {units(worth)} alpha staked through the index hotkey",
    )

    # The index hotkey has no key and no UID. It lends its stake weight to the subnet's
    # validators by rule: here to all four, a quarter each.
    children = await rig.chain.query(
        bt.storage.SubtensorModule.ChildKeys, [index_hotkey(netuid), netuid]
    )
    assert len(children) == VALIDATORS, children
    assert all(proportion == (2**64 - 1) // 4 for proportion, _ in children), children

    # The token does not rebase. It earns: what the validators earn on the stake is added
    # to it, so each token is worth more alpha than when it was bought.
    async def earned():
        rate = await rig.chain.runtime(bt.runtime_api.RailsApi.alpha_rate, [netuid])
        now = held * int(rate) // 10**18
        return now if now > worth else None

    grown = await wait_for("the token to earn", earned)
    show(
        f"{market['name']} earns",
        f"{units(held)} {spoke.symbol(token)} is worth {units(grown)} alpha, "
        f"+{(grown - worth) * 100 / worth:.4f}% since bought",
    )

    order = spoke.sell(USER_KEY, token, held, rails.to_stable(USER))
    answer = await rig.answer(order)
    assert not answer["refund"], f"the hub refunded the sale: {await rig.receipt(order)}"
    assert answer["asset"] == "stable"
    assert spoke.balance(token, USER) == held_before
    returned = spoke.balance(spoke.stable, USER) - (stable_before - paid)
    assert returned == answer["amount"] // STABLE_SCALE > 0, "the stablecoin did not come back"
    # Two pool fees and the price impact each way: well under a tenth on the rig's pools.
    assert returned > paid * 9 // 10, f"only {units(returned, 6)} USDC came back"
    # The sale releases the stake. The vault keeps a trace: the part of the earnings that
    # belongs to the shares nobody holds (the vault's guard against a first-buyer attack).
    assert await rig.staked(netuid) < staked_before + staked, "the stake was not released"
    show(f"sold {market['name']}", f"{units(held)} -> {units(returned, 6)} USDC back")


async def buy_and_sell_tao(rig: Rig) -> None:
    spoke = rig.spoke
    paid = 200 * USDC
    stable_before = spoke.balance(spoke.stable, USER)

    held_before = spoke.balance(spoke.tao, USER)
    order = spoke.deposit(USER_KEY, paid, rails.to_tao(USER))
    answer = await rig.answer(order)
    assert not answer["refund"] and answer["asset"] == "tao"
    held = spoke.balance(spoke.tao, USER) - held_before
    assert held == answer["amount"] > 0
    show("bought TAO", f"{units(paid, 6)} USDC -> {units(held)} TAO")

    # Sell half. The other half stays on the spoke, backed by the hub's reserve.
    sold = held // 2
    order = spoke.sell(USER_KEY, spoke.tao, sold, rails.to_stable(USER))
    answer = await rig.answer(order)
    assert not answer["refund"] and answer["asset"] == "stable"
    returned = spoke.balance(spoke.stable, USER) - (stable_before - paid)
    assert returned > paid * 99 // 200, f"only {units(returned, 6)} USDC came back"
    assert spoke.balance(spoke.tao, USER) == held_before + held - sold
    show("sold TAO", f"{units(sold)} TAO -> {units(returned, 6)} USDC back")


async def buy_credits(rig: Rig, market: dict) -> None:
    spoke, netuid, service = rig.spoke, market["netuid"], market["service"]
    paid = 50 * USDC
    before = rig.credits_of(netuid, service, USER)

    order = spoke.deposit(USER_KEY, paid, rails.to_credits(netuid, service, USER))
    receipt = await rig.receipt(order)
    assert receipt["status"] == "settled", receipt

    async def emitted():
        return rig.credits_events(order)

    (event,) = await wait_for("the gateway's CreditsPurchased event", emitted)
    assert event["beneficiary"].lower() == USER.lower()
    assert event["netuid"] == netuid
    assert event["service"] == ss58_to_pubkey(service)
    gamma = event["gamma"]
    assert gamma > 0
    # 1 gamma is one dollar of alpha burned, valued at the lower of the subnet's slow price
    # and its spot price: never more credit than the dollars paid. On a localnet, where a
    # subnet's price climbs by the minute, the slow price is well below the spot price.
    assert 0 < gamma <= paid * STABLE_SCALE, units(gamma)
    assert rig.credits_of(netuid, service, USER) == before + gamma
    total = await rig.chain.rails.credits_spent(netuid, service, SPOKE_CHAIN_ID, USER)
    assert float(total) * UNIT >= gamma
    # The payer is the address on the spoke's chain. The same address on another chain
    # is another payer, with no credit.
    assert rig.credits_of(netuid, service, USER, chain_id=1) == 0
    assert await rig.chain.rails.credits_spent(netuid, service, 1, USER) == "0"
    # Nothing rests on the way: the hub's account holds no tUSD and no TAO, and nothing
    # is paid out on the spoke for credits.
    assert not spoke.answers(order)
    show(
        f"bought {market['name']} credits",
        f"{units(paid, 6)} USDC -> {units(gamma)} gamma burned at the service for "
        f"evm:{SPOKE_CHAIN_ID}:{USER.lower()}, in one step on the hub",
    )


async def refund(rig: Rig, market: dict) -> None:
    spoke = rig.spoke
    paid = 25 * USDC
    stable_before = spoke.balance(spoke.stable, USER)

    # No pool gives this much alpha for 25 dollars: the hub must refuse the order.
    order = spoke.deposit(USER_KEY, paid, rails.to_alpha(market["netuid"], USER), min_out=10**18)
    answer = await rig.answer(order)
    assert answer["refund"] and answer["asset"] == "stable"
    assert spoke.balance(spoke.stable, USER) == stable_before, "the refund is not whole"
    receipt = await rig.receipt(order)
    assert receipt["status"] == "refunded", receipt
    show("refund", f"{units(paid, 6)} USDC returned in full ({receipt['error']})")


async def leave_from_bittensor(rig: Rig) -> None:
    """Alice sells TAO for tUSD in the pool, then sends the tUSD out as the stablecoin."""
    alice = dev_wallet()
    chain, spoke = rig.chain, rig.spoke
    address = alice.coldkey.ss58_address

    before = int(await chain.query(bt.storage.Tusd.Balances, [address]) or 0)
    result = await chain.execute(bt.intents.SwapPool(sell="tao", amount=1.0), alice)
    assert result.success, result.message
    held = int(await chain.query(bt.storage.Tusd.Balances, [address]) or 0) - before
    assert held > 0
    stable_before = spoke.balance(spoke.stable, USER)
    before = await rig.transport()
    result = await chain.execute(
        bt.intents.BridgeOut(
            bridge=SPOKE_BRIDGE,
            pay_with="tusd",
            amount=held / UNIT,
            receive="stable",
            to_address=USER,
        ),
        alice,
    )
    assert result.success, result.message

    async def released():
        return spoke.balance(spoke.stable, USER) - stable_before

    arrived = await wait_for("the stablecoin of the exit", released)
    assert arrived == held // STABLE_SCALE
    # The exit paid the reserve for one message into the spoke's account, on top of what
    # it sent. Its message left, and the account paid what the transport charged for it.
    after = await rig.transport()
    assert after.sent == before.sent + 1, (before, after)
    assert after.budget == before.budget + MESSAGE_RESERVE - TRANSPORT_FEE, (before, after)
    show(
        "left Bittensor",
        f"1 TAO -> {units(held)} tUSD -> {units(arrived, 6)} USDC on the spoke. The exit "
        f"paid {units(MESSAGE_RESERVE)} TAO into the spoke's account on the hub; the "
        f"transport charged {units(TRANSPORT_FEE)} TAO for its message",
    )


async def who_paid(rig: Rig, first_order: int, coin_before: int, start: Transport) -> None:
    """The protocol paid for every message. On the spoke, the portal paid the transport's
    charge for each order from the coin that the protocol keeps at it. On the hub, the
    spoke's account paid exactly what the transport charged for each message, and the
    gateway kept nothing. A payer paid nothing but what its order paid with: a deposit
    and a sale take no coin."""
    spoke = rig.spoke
    orders = spoke.next_order() - first_order
    spent = coin_before - spoke.native_balance(spoke.portal)
    assert orders > 0 and spent == orders * TRANSPORT_FEE * WEI_PER_RAO, (orders, spent)
    # A deposit that brings coin is refused: there is nothing for a payer to pay.
    destination = rails.to_tao(USER)
    data = rails.encode_deposit(10 * USDC, destination, 0, 2**63)
    try:
        spoke.send(USER_KEY, spoke.vault, data, value=1)
        took = True
    except (EvmRpcError, RuntimeError):
        took = False
    assert not took, "the vault took coin with a deposit"

    end = await rig.transport()
    sent = end.sent - start.sent
    # One exit paid the reserve for a message in. The rest of the change is what the
    # account paid the transport: its charge for each message.
    charged = start.budget + MESSAGE_RESERVE - end.budget
    assert sent > 0 and charged == sent * TRANSPORT_FEE, (sent, charged)
    # The hub handed the gateway that much, and the gateway paid all of it on: it holds
    # what it held before.
    assert end.gateway == start.gateway, (start, end)
    show(
        "who paid for the messages",
        f"the protocol: the portal paid the transport {units(spent, 18)} ETH for {orders} "
        f"orders and holds {units(spoke.native_balance(spoke.portal), 18)} ETH for more; "
        f"the spoke's account on the hub paid {units(charged)} TAO for {sent} messages "
        f"and can pay {units(end.budget)} TAO more; the gateway holds {end.gateway} rao, "
        f"as before; a payer paid nothing but what its order paid with",
    )


async def set_message_terms(rig: Rig, reserve: int, ceiling: int) -> None:
    """Root sets what the hub pays the transport for one message to the spoke."""
    call = bt.calls.Rails.set_message_reserve(bridge=SPOKE_BRIDGE, reserve=reserve, ceiling=ceiling)
    await submit(rig.chain, call, dev_wallet(), root=True)


async def deferred_order(rig: Rig) -> tuple[int, int]:
    """An order that settles on the hub while its answer is deferred: the transport
    charges more for the answer than the hub pays, and the keeper adds nothing. Returns
    the order, and the number of the hub's message that answers it."""
    spoke = rig.spoke
    before = await rig.transport()
    order = spoke.deposit(USER_KEY, 10 * USDC, rails.to_tao(USER))
    receipt = await rig.receipt(order)
    assert receipt["status"] == "settled", receipt

    async def deferred():
        now = await rig.transport()
        return now if len(now.deferred) > len(before.deferred) else None

    after = await wait_for(f"the keeper to defer the answer to order {order}", deferred)
    (message,) = set(after.deferred) - set(before.deferred)
    # The answer left the line and not the hub: nothing was paid, and nothing arrived.
    assert after == replace(before, deferred=after.deferred), (before, after)
    assert not spoke.answers(order)
    return order, message


async def a_charge_that_is_not_paid_for(rig: Rig) -> None:
    """The transport charges more than the hub pays for a message. Orders still settle,
    and their answers are deferred: they leave the line and stay in the hub. The newer
    answer leaves first, when its receiver pays the difference. The older one leaves by
    itself when the hub may pay the difference from what the spoke's account can spare."""
    spoke, hub = rig.spoke, rig.hub_evm
    reserve = TRANSPORT_FEE // 2

    # The hub pays half the charge for a message, and no more.
    await set_message_terms(rig, reserve, reserve)
    try:
        tokens = spoke.balance(spoke.tao, USER)
        older, older_message = await deferred_order(rig)
        newer, newer_message = await deferred_order(rig)
        assert newer_message > older_message, (older_message, newer_message)

        # The receiver has the gateway send the newer answer, and pays what the hub does
        # not. What was sent along and not needed comes back.
        before = await rig.transport()
        payer_before = int(hub.call("eth_getBalance", [USER, "latest"]), 16)
        sent = send(
            hub,
            USER_KEY,
            rig.gateway,
            rails.encode_send(SPOKE_BRIDGE, newer_message),
            value=1_000 * TRANSPORT_FEE * WEI_PER_RAO,
        )
        gas = int(sent["gasUsed"], 16) * int(sent["effectiveGasPrice"], 16)
        paid = payer_before - int(hub.call("eth_getBalance", [USER, "latest"]), 16) - gas
        assert paid == (TRANSPORT_FEE - reserve) * WEI_PER_RAO, paid
        second = await rig.answer(newer)
        after = await rig.transport()
        # The hub paid the reserve and no more, and the gateway kept nothing. The older
        # answer is still deferred: the spoke takes the hub's messages in any order.
        expected = Transport(
            before.budget - reserve, before.gateway, before.sent + 1, (older_message,)
        )
        assert after == expected, (after, expected)
        assert not spoke.answers(older)

        # The admin lets the hub pay up to twice the charge for a message. The spoke's
        # account has TAO to spare, so the keeper sends the older answer: nobody pays the
        # gateway.
        await set_message_terms(rig, reserve, 2 * TRANSPORT_FEE)
        first = await rig.answer(older)
        before, after = after, await rig.transport()
        # The account paid the whole charge: the message's reserve, and the rest from what
        # it could spare.
        expected = Transport(before.budget - TRANSPORT_FEE, before.gateway, before.sent + 1, ())
        assert after == expected, (after, expected)
        assert spoke.balance(spoke.tao, USER) - tokens == first["amount"] + second["amount"]
    finally:
        await set_message_terms(rig, MESSAGE_RESERVE, MESSAGE_CEILING)
    show(
        "a charge that is not paid for",
        f"the transport charged {TRANSPORT_FEE} rao and the hub paid at most {reserve}: two "
        f"orders settled and their answers were deferred. The newer one left first, when "
        f"its receiver paid the other {paid // WEI_PER_RAO} rao. The older one left by "
        f"itself when the hub could pay the rest from what the spoke's account can spare",
    )


async def no_order_without_a_slot(rig: Rig) -> None:
    """The hub's answers do not leave, so the order limit that they carry does not reach
    the portal. When the portal has used its last slot it takes no order, and the payer
    keeps the funds. When the answers leave, the slots come back, and the portal takes
    orders again."""
    spoke = rig.spoke
    reserve = TRANSPORT_FEE // 2
    paid = 10 * USDC

    async def slots_are_back():
        return spoke.order_slots() == ORDER_SLOTS

    # The hub pays half the charge for a message, and nobody pays the rest.
    await set_message_terms(rig, reserve, reserve)
    try:
        tokens = spoke.balance(spoke.tao, USER)
        assert spoke.order_slots() == ORDER_SLOTS, spoke.order_slots()
        # Each order uses a slot. Its answer would bring a higher limit, and is deferred.
        orders = [(await deferred_order(rig))[0] for _ in range(ORDER_SLOTS)]
        assert spoke.order_slots() == 0

        # The hub has not promised to answer one more order. The portal refuses it, and
        # nothing leaves the payer's wallet.
        stable = spoke.balance(spoke.stable, USER)
        sent = spoke.next_order()
        try:
            spoke.deposit(USER_KEY, paid, rails.to_tao(USER))
            refused = False
        except EvmRpcError:
            refused = True
        assert refused, "the portal took an order without a slot"
        assert spoke.balance(spoke.stable, USER) == stable
        assert spoke.next_order() == sent

        # Root lets the hub pay up to twice the charge for a message. The keeper sends the
        # deferred answers, and they bring the limit that gives the slots back.
        await set_message_terms(rig, reserve, 2 * TRANSPORT_FEE)
        answers = [await rig.answer(order) for order in orders]
        await wait_for("the portal's order slots", slots_are_back)
        assert spoke.balance(spoke.tao, USER) - tokens == sum(a["amount"] for a in answers)
    finally:
        await set_message_terms(rig, MESSAGE_RESERVE, MESSAGE_CEILING)

    # The portal takes orders again.
    order = spoke.deposit(USER_KEY, paid, rails.to_tao(USER))
    answer = await rig.answer(order)
    assert not answer["refund"] and answer["asset"] == "tao", answer
    await wait_for("the portal's order slots", slots_are_back)
    show(
        "no order without a slot",
        f"the answers to {ORDER_SLOTS} orders were deferred, and with them the order limit "
        f"that gives the portal its {ORDER_SLOTS} slots back. The portal refused the next "
        f"order, and the payer kept the {units(paid, 6)} USDC. When the hub paid for the "
        f"answers they left, the slots came back, and the next order settled",
    )


async def a_payment_that_the_spoke_cannot_make(rig: Rig) -> None:
    """The hub's answers to two orders pay the stablecoin to an address that its issuer
    blocks. The portal cannot carry them out, so the order limit that they bring does not
    arrive: the portal is two slots short, and the hub counts all its slots as out. The
    keeper has the hub send the limit again, in a message of its own, and pays for that
    message. The portal holds all its slots. When the issuer lifts the block the
    payments arrive, and they give the portal no slot twice."""
    chain, spoke = rig.chain, rig.spoke
    sold = UNIT // 100
    block = "setBlocked(address,bool)"

    async def hub_bridge():
        (bridge,) = [b for b in await chain.rails.bridges() if b["bridge"] == SPOKE_BRIDGE]
        return bridge

    async def slots_are_back():
        return spoke.order_slots() == ORDER_SLOTS

    await wait_for("the portal's order slots", slots_are_back)
    before = await rig.transport()
    limit = spoke.order_limit()
    # What the address holds from an earlier run of this script on the same rig.
    held = spoke.balance(spoke.stable, BLOCKED)
    spoke.send(USER_KEY, spoke.stable, calldata(block, ["address", "bool"], [BLOCKED, True]))
    try:
        orders = [spoke.sell(USER_KEY, spoke.tao, sold, rails.to_stable(BLOCKED)) for _ in range(2)]
        for order in orders:
            receipt = await rig.receipt(order)
            assert receipt["status"] == "settled", receipt

        async def answers_left():
            now = await rig.transport()
            return now.sent == before.sent + len(orders) and not now.deferred

        # The answers left the hub, each with a limit that is one higher. The stablecoin
        # refuses the transfers, so the portal carries neither out: it has the old limit,
        # and two slots. The hub counts every slot as out, and gives no more.
        await wait_for("the hub's answers to leave", answers_left)
        bridge = await hub_bridge()
        assert bridge["order_limit"] == limit + len(orders), (bridge, limit)
        assert bridge["order_slots"] == bridge["max_order_slots"] == ORDER_SLOTS, bridge
        assert spoke.order_limit() == limit
        assert spoke.order_slots() == ORDER_SLOTS - len(orders)
        assert not any(spoke.answers(order) for order in orders)

        # The keeper sees that the hub's limit has not arrived, and has the hub send it
        # again. Anyone can, for the ceiling of the bridge. The limit is a total: the
        # portal holds all its slots, and the payments are still not made.
        await wait_for("the hub's order limit to reach the portal", slots_are_back)
        assert spoke.order_limit() == limit + len(orders)
        assert not any(spoke.answers(order) for order in orders)
        assert spoke.balance(spoke.stable, BLOCKED) == held
        after = await rig.transport()
        resent = after.sent - before.sent - len(orders)
        assert resent >= 1 and not after.deferred, (before, after)
        # The keeper paid the ceiling for each such message into the spoke's account,
        # and the account paid the transport for all that left.
        paid_in = resent * MESSAGE_CEILING
        charged = (after.sent - before.sent) * TRANSPORT_FEE
        assert after.budget == before.budget + paid_in - charged, (before, after)
    finally:
        spoke.send(USER_KEY, spoke.stable, calldata(block, ["address", "bool"], [BLOCKED, False]))

    # The issuer lifted the block. The transport tries again, and the payments arrive.
    answers = [await rig.answer(order) for order in orders]
    assert all(a["asset"] == "stable" and not a["refund"] for a in answers), answers
    arrived = spoke.balance(spoke.stable, BLOCKED) - held
    assert arrived == sum(a["amount"] // STABLE_SCALE for a in answers) > 0, answers
    # Their limits are below what the portal holds: no slot counts twice.
    assert spoke.order_limit() == limit + len(orders)
    assert spoke.order_slots() == ORDER_SLOTS
    assert (await hub_bridge())["order_slots"] == ORDER_SLOTS
    show(
        "a payment that the spoke cannot make",
        f"the hub's answers to {len(orders)} orders paid USDC to an address that the "
        f"stablecoin blocked. The portal could not carry them out, so their order limit "
        f"did not arrive: the portal held {ORDER_SLOTS - len(orders)} of its {ORDER_SLOTS} "
        f"slots, and the hub counted all {ORDER_SLOTS} as out. The keeper had the hub send "
        f"the limit again, and paid {units(paid_in)} TAO for that: the portal held "
        f"{ORDER_SLOTS} slots. When the block was lifted, {units(arrived, 6)} USDC arrived, "
        f"and the portal still held {ORDER_SLOTS} slots",
    )


async def a_message_that_the_gateway_cannot_hand_over(rig: Rig) -> None:
    """The gateway cannot hand a message to the transport: here, because its guardian
    paused it. The message stays at the head of its queue. When it has been there for long
    enough, the keeper defers it on the hub, with a key that has no power. The message
    leaves when the gateway can send it."""
    chain, spoke, hub = rig.chain, rig.spoke, rig.hub_evm
    timelock = load_json(DEPLOYMENTS / "hub.local.json")["timelock"]
    stale_after = int(await chain.constant(bt.constants.Rails.StaleAfter))
    before = await rig.transport()
    tokens = spoke.balance(spoke.tao, USER)

    send(hub, GUARDIAN_KEY, rig.gateway, calldata("pause()", [], []))
    try:
        # A payment that starts on Bittensor queues a message. The gateway cannot take it.
        exit_ = bt.intents.BridgeOut(
            bridge=SPOKE_BRIDGE, pay_with="tao", amount=0.01, receive="tao", to_address=USER
        )
        result = await chain.execute(exit_, dev_wallet())
        assert result.success, result.message

        async def deferred():
            now = await rig.transport()
            return now.deferred if len(now.deferred) > len(before.deferred) else None

        # The keeper is not the gateway and not root. It defers the message when the
        # message has been at the head of the queue for long enough, and not before.
        (message,) = await wait_for("the keeper to defer the stale message", deferred)
        assert spoke.balance(spoke.tao, USER) == tokens
    finally:
        # The owner resumes the gateway: on the rig, a multisig through a timelock with
        # no delay.
        timelocked(hub, timelock, rig.gateway, calldata("unpause()", [], []))

    async def arrived():
        return spoke.balance(spoke.tao, USER) - tokens

    # The keeper sends the deferred message, and the payment arrives.
    amount = await wait_for("the deferred payment", arrived)
    after = await rig.transport()
    assert after.sent == before.sent + 1 and not after.deferred, (before, after)
    show(
        "a message that the gateway cannot hand over",
        f"the gateway was paused, and message {message} stayed at the head of the queue. "
        f"After {stale_after} blocks there, the keeper deferred it on the hub, as anyone "
        f"can. When the gateway resumed, the keeper sent the message: {units(amount)} TAO "
        f"arrived",
    )


def refused(spoke: Spoke, amount: int, destination: rails.Destination) -> bool:
    """Whether the portal refuses a deposit of `amount` of the user's stablecoin for
    `destination`. A refused deposit takes nothing and sends no order."""
    held = spoke.balance(spoke.stable, USER)
    sent = spoke.next_order()
    try:
        spoke.deposit(USER_KEY, amount, destination)
    except (EvmRpcError, RuntimeError):
        assert spoke.balance(spoke.stable, USER) == held, "a refused deposit took funds"
        assert spoke.next_order() == sent, "a refused deposit sent an order"
        return True
    return False


async def the_limits_of_the_chain(rig: Rig, market: dict) -> None:
    """The spoke's chain has limits in dollars, which the hub's root sets and the hub
    enforces. The portal keeps a copy and refuses a deposit that does not fit before it
    takes the stablecoin. No limit of the hub passes the portal's own ceiling."""
    chain, spoke, alice = rig.chain, rig.spoke, dev_wallet()
    netuid = market["netuid"]
    to_tao, to_alpha = rails.to_tao(USER), rails.to_alpha(netuid, USER)
    ceiling = {name: int(setting(f"CEILING_{name}")) for name in ("MESSAGE", "CHAIN_HOURLY")}
    spoke.mint_stable(USER_KEY, USER, 30_000 * USDC)
    # The steps before used the portal's windows, which refill by the spoke's clock. When
    # a rate falls, a window gives back what is in use at the lower rate. The lowest rate
    # of this step is 60 dollars an hour, and no step before had more than 100 dollars
    # of one subnet in use: two hours give all of it back.
    spoke.pass_time(2 * 3_600)

    # The rig runs under the limits that a chain starts with: the hub and the portal
    # hold the same ones.
    assert await chain.query(bt.storage.Rails.BridgeLimits, [SPOKE_CHAIN]) == FIRST_LIMITS
    assert spoke.limits() == portal_limits(FIRST_LIMITS)
    least, most = spoke.deposit_bounds(to_tao)
    assert least == 5 * USDC and 0 < most <= 2_000 * USDC, (least, most)

    # Too small and too large: the portal takes neither.
    assert refused(spoke, 5 * USDC - 1, to_tao)
    assert refused(spoke, 2_000 * USDC + 1, to_tao)

    # Root lowers the most of one message to 50 dollars. The hub tells the portal, and
    # the portal holds the new limit.
    await set_limits(chain, spoke, alice, {**FIRST_LIMITS, "per_message": 50 * UNIT})
    assert spoke.limits()["per_message"] == 50 * UNIT
    assert refused(spoke, 50 * USDC + 1, to_tao)
    answer = await rig.answer(spoke.deposit(USER_KEY, 50 * USDC, to_tao))
    assert not answer["refund"], answer

    # Root raises two limits far above the portal's ceiling. The portal keeps to its
    # ceiling, which only its owner moves.
    wide = {**FIRST_LIMITS, "per_message": 10**6 * UNIT, "chain_hourly": 10**6 * UNIT}
    await set_limits(chain, spoke, alice, wide)
    applied = spoke.limits()
    assert applied["per_message"] == ceiling["MESSAGE"] * UNIT, applied
    assert applied["chain_hourly"] == ceiling["CHAIN_HOURLY"] * UNIT, applied
    assert refused(spoke, ceiling["MESSAGE"] * USDC + 1, to_tao)
    await set_limits(chain, spoke, alice, FIRST_LIMITS)
    assert spoke.limits() == portal_limits(FIRST_LIMITS)

    # Root gives the subnet an hourly rate of its own: 60 dollars. A deposit of 50 for
    # the subnet's token fits, and the next 20 do not, until the hour has given them back.
    async def subnet_rate(hourly):
        call = bt.calls.Rails.set_bridge_netuid_limit(
            chain=SPOKE_CHAIN, netuid=netuid, hourly=hourly
        )
        await submit(chain, call, alice, root=True)
        expected = FIRST_LIMITS["netuid_hourly"] if hourly is None else hourly

        async def copied():
            rate = spoke.call(spoke.portal, "netuidHourly(uint16)", ["uint16"], [netuid])
            return rails.decode_uint(rate) == expected

        await wait_for(f"the hourly rate of subnet {netuid} to reach the portal", copied)

    await subnet_rate(60 * UNIT)
    try:
        answer = await rig.answer(spoke.deposit(USER_KEY, 50 * USDC, to_alpha))
        assert not answer["refund"], answer
        assert refused(spoke, 20 * USDC, to_alpha)
        # The window has 10 dollars left, and what the seconds since the deposit gave
        # back: a dollar a minute.
        _, most = spoke.deposit_bounds(to_alpha)
        assert 10 * USDC <= most < 12 * USDC, most
        # A deposit that names no subnet uses the chain's rate alone.
        assert not refused(spoke, 20 * USDC, to_tao)
        spoke.pass_time(3_600)
        answer = await rig.answer(spoke.deposit(USER_KEY, 20 * USDC, to_alpha))
        assert not answer["refund"], answer
    finally:
        await subnet_rate(None)

    hub = await chain.rails.bridge_limits(SPOKE_BRIDGE, netuid)
    show(
        "the limits of the chain",
        f"the portal refused a deposit under {units(least, 6)} USDC and one over 2,000 "
        f"before it took a cent. Root lowered the most of one message to 50 dollars, and "
        f"the portal held that limit when the hub's message arrived. Root raised two "
        f"limits to a million dollars, and the portal kept to its ceiling of "
        f"{ceiling['MESSAGE']:,} a message. A subnet's own rate of 60 dollars an hour let "
        f"50 through, refused 20, and took them an hour later. The hub holds version "
        f"{hub['version']} of the limits, with ${hub['escrow']} of ${hub['escrow_cap']} in "
        f"escrow",
    )


async def a_contract_wallet_pays(rig: Rig, market: dict) -> None:
    """A payer need not have a key. A contract wallet deposits for credits, and the credit
    is for the wallet on the spoke's chain. A refund returns to the wallet. The service
    then verifies requests: a key's without any chain, the wallet's by asking the wallet
    on the spoke (ERC-1271), and those of a wallet that is not deployed yet through its
    factory, in one read-only call (EIP-6492)."""
    chain, spoke = rig.chain, rig.spoke
    netuid, service = market["netuid"], market["service"]
    factory, multicall = rig.helpers["walletFactory"], rig.helpers["multicall3"]
    deploy = "deploy(address)"

    def wallet_of(owner: str) -> str:
        return rails.decode_address(spoke.call(factory, "walletOf(address)", ["address"], [owner]))

    # The user's contract wallet: the user's key owns it, and it has an address of its own.
    wallet = wallet_of(USER)
    if spoke.code(wallet) == "0x":
        spoke.send(USER_KEY, factory, calldata(deploy, ["address"], [USER]))
    assert spoke.code(wallet) != "0x" and wallet.lower() != USER.lower()

    def through_wallet(target: str, data: str) -> dict:
        call = calldata(
            "execute(address,bytes)", ["address", "bytes"], [target, bytes.fromhex(data[2:])]
        )
        return spoke.send(USER_KEY, wallet, call)

    def wallet_deposit(destination: rails.Destination, min_out: int = 0) -> int:
        data = rails.encode_deposit(paid, destination, min_out, int(time.time()) + 3_600)
        return rails.order_nonce(through_wallet(spoke.vault, data), spoke.portal)

    paid = 40 * USDC
    spoke.mint_stable(USER_KEY, wallet, 2 * paid)
    through_wallet(spoke.stable, rails.encode_approve(spoke.vault, 2**256 - 1))
    before = rig.credits_of(netuid, service, wallet)
    owners_before = rig.credits_of(netuid, service, USER)

    # The wallet deposits for credits for itself: it holds the stablecoin and no coin.
    order = wallet_deposit(rails.to_credits(netuid, service, wallet))
    receipt = await rig.receipt(order)
    assert receipt["status"] == "settled", receipt
    gamma = rig.credits_of(netuid, service, wallet) - before
    assert gamma > 0
    # The credit is for the wallet on the spoke's chain: not for its owner's address,
    # and not for the wallet's address on another chain.
    assert rig.credits_of(netuid, service, USER) == owners_before
    assert rig.credits_of(netuid, service, wallet, chain_id=1) == 0
    payer = {"Evm": {"chain_id": SPOKE_CHAIN_ID, "address": wallet}}
    total = await chain.query(
        bt.storage.SubtensorModule.GammaSpentByPayer, [netuid, service, payer]
    )
    assert int(total) == before + gamma

    # An order of the wallet that the hub cannot settle returns to the wallet.
    held = spoke.balance(spoke.stable, wallet)
    refund = await rig.answer(wallet_deposit(rails.to_alpha(netuid, wallet), min_out=10**18))
    assert refund["refund"] and refund["to"].lower() == wallet.lower(), refund
    assert spoke.balance(spoke.stable, wallet) == held

    # The service verifies who signs a request.
    body = b'{"prompt": "hello"}'
    request = {"method": "POST", "path": "/generate", "self_hotkey_ss58": service}

    def eth_call(chain_id: int, call: dict) -> str:
        assert chain_id == SPOKE_CHAIN_ID, "the service asks the payer's chain"
        return spoke.rpc.eth_call(call)

    def signed(address: str, key, wrap=lambda signature: signature) -> dict:
        """A request of the payer that `address` is on the spoke, signed with `key`."""
        payer, nonce = http_auth_evm.credit_key(SPOKE_CHAIN_ID, address), time.time_ns()
        payload = http_auth_evm.build_payload(
            method="POST",
            path="/generate",
            body=body,
            nonce_ns=nonce,
            payer=payer,
            receiver_ss58=service,
        )
        signature = bytes(Account.sign_message(encode_defunct(primitive=payload), key).signature)
        return http_auth_evm.headers_for(
            payer=payer, receiver_ss58=service, nonce_ns=nonce, signature=wrap(signature)
        )

    # A key: the service asks no chain.
    caller = http_auth_evm.verify(signed(USER, USER_KEY), body, **request)
    assert caller.payer == f"evm:{SPOKE_CHAIN_ID}:{USER.lower()}" and not caller.contract_wallet
    # The wallet: its owner signs, and the wallet on the spoke says that the signature
    # is its own.
    caller = http_auth_evm.verify(signed(wallet, USER_KEY), body, eth_call=eth_call, **request)
    assert caller.payer == f"evm:{SPOKE_CHAIN_ID}:{wallet.lower()}" and caller.contract_wallet
    # Not the signature of another key, and not without the payer's chain.
    stranger = Account.create()
    for headers, read in (
        (signed(wallet, stranger.key), eth_call),
        (signed(wallet, USER_KEY), None),
    ):
        try:
            http_auth_evm.verify(headers, body, eth_call=read, **request)
            verified = True
        except http_auth.BadSignature:
            verified = False
        assert not verified, "a request verified that the wallet did not sign"

    # A wallet that is not deployed yet. Someone buys credits for its address, and its
    # owner signs a request: the signature carries the factory's call that deploys the
    # wallet, and the service has the spoke run that call and the question in one read.
    owner = Account.create()
    unborn = wallet_of(owner.address)
    assert spoke.code(unborn) == "0x"
    order = spoke.deposit(USER_KEY, 10 * USDC, rails.to_credits(netuid, service, unborn))
    receipt = await rig.receipt(order)
    assert receipt["status"] == "settled", receipt
    assert rig.credits_of(netuid, service, unborn) > 0

    def wrap(signature: bytes) -> bytes:
        deployment = bytes.fromhex(calldata(deploy, ["address"], [owner.address])[2:])
        wrapped = abi_encode(["address", "bytes", "bytes"], [factory, deployment, signature])
        return wrapped + bytes.fromhex("6492" * 16)

    caller = http_auth_evm.verify(
        signed(unborn, owner.key, wrap), body, eth_call=eth_call, multicall3=multicall, **request
    )
    assert caller.payer == f"evm:{SPOKE_CHAIN_ID}:{unborn.lower()}" and caller.contract_wallet
    # The read deployed nothing.
    assert spoke.code(unborn) == "0x"
    show(
        "a contract wallet pays",
        f"the wallet {wallet} deposited {units(paid, 6)} USDC with no coin: "
        f"{units(gamma)} gamma were burned at the service for "
        f"evm:{SPOKE_CHAIN_ID}:{wallet.lower()}, and none for its owner's address. A "
        f"deposit that the hub refused returned to the wallet. The service verified a "
        f"key's request with no chain, the wallet's by asking the wallet on the spoke, "
        f"and that of a wallet that is not deployed yet through its factory",
    )


async def a_validator_basket(rig: Rig) -> None:
    """A deposit buys the token of a validator basket: TAO staked on the root network at
    the basket's validators, by their weights. The token sells for the stablecoin and
    for canonical TAO, and a sale below its minimum returns the tokens."""
    chain, spoke, api = rig.chain, rig.spoke, bt.runtime_api.RailsApi
    basket, token = rig.basket["basket"], rig.basket["token"]
    weights = [validator["weight"] for validator in rig.basket["validators"]]
    # The portal's windows refill by the spoke's clock: the steps before used them.
    spoke.pass_time(3_600)
    paid = 400 * USDC
    spoke.mint_stable(USER_KEY, USER, paid)

    async def stakes() -> list[int]:
        return [int(stake) for _, stake in await chain.runtime(api.basket_stakes, [basket])]

    before, held_before = await stakes(), spoke.balance(token, USER)
    order = spoke.deposit(USER_KEY, paid, rails.to_basket(basket, USER))
    answer = await rig.answer(order)
    assert not answer["refund"], f"the hub refunded the purchase: {await rig.receipt(order)}"
    assert answer["asset"] == "basket" and answer["basket"] == basket, answer
    held = spoke.balance(token, USER) - held_before
    assert held == answer["amount"] > 0, "the basket's token is not in the wallet"
    # Root has no pool: a TAO staked there is a TAO. So the new shares are worth what
    # was staked for them, at the rate of the basket.
    staked = await stakes()
    added = sum(staked) - sum(before)
    rate = int(await chain.runtime(api.basket_rate, [basket]))
    assert rate >= 10**18 and abs(held * rate // 10**18 - added) <= 1_000, (held, rate, added)
    # The stake is at the validators by their weights. Staking kept the existential
    # deposit in the basket's account, out of the last part of the first purchase.
    for stake, weight in zip(staked, weights):
        assert abs(stake - sum(staked) * weight // 10**6) <= 1_000_000, (staked, weights)
    show(
        "bought a validator basket",
        f"{units(paid, 6)} USDC -> {units(held)} {spoke.symbol(token)}: "
        + ", ".join(f"{units(stake)} TAO" for stake in staked)
        + " staked on root",
    )

    # Anyone claims what the stake earned at a validator. It is staked there, and counts
    # for the tokens over one basket period. The hub takes no harvest that brings less
    # than its least: so soon after the purchase a claim brings nothing, or too little.
    alice = dev_wallet()
    for validator in rig.basket["validators"]:
        call = bt.calls.Rails.harvest_basket(basket=basket, validator=validator["validator"])
        result = await chain.submit_call(call, alice)
        too_small = result.error is not None and result.error.name == "HarvestTooSmall"
        assert result.success or too_small, result.message
    assert sum(await stakes()) >= sum(staked)

    # Half of the tokens for the stablecoin: the TAO is unstaked from every validator and
    # sold in the canonical pool.
    stable_before = spoke.balance(spoke.stable, USER)
    order = spoke.sell(USER_KEY, token, held // 2, rails.to_stable(USER))
    answer = await rig.answer(order)
    assert not answer["refund"], f"the hub refunded the sale: {await rig.receipt(order)}"
    returned = spoke.balance(spoke.stable, USER) - stable_before
    assert answer["asset"] == "stable" and returned == answer["amount"] // STABLE_SCALE
    # The pool's fee and the price impact, each way.
    assert returned > paid // 2 * 9 // 10, f"only {units(returned, 6)} USDC came back"

    # A quarter for canonical TAO: one for one.
    tao_before = spoke.balance(spoke.tao, USER)
    order = spoke.sell(USER_KEY, token, held // 4, rails.to_tao(USER))
    answer = await rig.answer(order)
    assert not answer["refund"], f"the hub refunded the sale: {await rig.receipt(order)}"
    received = spoke.balance(spoke.tao, USER) - tao_before
    assert received == answer["amount"] and held // 4 - 1 <= received, (received, held // 4)

    # A sale that asks for more TAO than the tokens are worth is refunded: the portal
    # mints the tokens back.
    left = spoke.balance(token, USER)
    order = spoke.sell(USER_KEY, token, left // 2, rails.to_tao(USER), min_out=10 * left)
    answer = await rig.answer(order)
    assert answer["refund"] and answer["asset"] == "basket", answer
    assert spoke.balance(token, USER) == left
    show(
        "sold a validator basket",
        f"{units(held // 2)} -> {units(returned, 6)} USDC, {units(held // 4)} -> "
        f"{units(received)} canonical TAO, and a sale below its minimum came back",
    )


async def invariants(rig: Rig) -> None:
    chain, spoke = rig.chain, rig.spoke
    storage = bt.storage

    # Every tUSD the bridge has outstanding is backed by the stablecoin in the vault.
    outstanding = int(await chain.query(storage.Tusd.BridgeOutstanding, [SPOKE_BRIDGE]) or 0)
    locked = spoke.balance(spoke.stable, spoke.vault)
    assert locked * STABLE_SCALE >= outstanding, (locked, outstanding)
    # The portal counts as in escrow what the hub counts as locked at it, and the vault
    # holds the escrow and what it still owes.
    escrowed = spoke.escrowed()
    owed = rails.decode_uint(spoke.call(spoke.portal, "totalOwed()", [], []))
    assert escrowed * STABLE_SCALE >= outstanding, (escrowed, outstanding)
    assert locked == escrowed + owed, (locked, escrowed, owed)
    # The escrow is within the cap of the chain, on the hub and at the portal.
    cap = FIRST_LIMITS["escrow_cap"]
    hub_escrow = await chain.runtime(bt.runtime_api.RailsApi.chain_escrow, [SPOKE_CHAIN])
    assert int(hub_escrow) == outstanding <= cap, (hub_escrow, outstanding)
    assert escrowed * STABLE_SCALE <= cap, escrowed

    # Canonical TAO on the spoke is what the hub minted, and the hub's reserve covers it.
    supply = int(await chain.query(storage.Rails.TaoSupply, [SPOKE_BRIDGE]) or 0)
    assert spoke.total_supply(spoke.tao) == supply
    reserve = (await chain.balances.balance(RESERVE_ACCOUNT)).rao
    assert reserve >= supply, (reserve, supply)

    # Each alpha token's supply on the spoke is the shares the hub minted for the spoke.
    for market in rig.markets:
        shares = int(
            await chain.query(storage.Rails.AlphaSupply, [market["netuid"], SPOKE_BRIDGE]) or 0
        )
        assert spoke.total_supply(market["token"]) == shares, market

    # The basket token's supply on the spoke is the shares the hub minted for the spoke.
    basket = rig.basket
    shares = int(
        await chain.query(storage.Rails.BasketSupply, [basket["basket"], SPOKE_BRIDGE]) or 0
    )
    assert spoke.total_supply(basket["token"]) == shares, basket

    show(
        "invariants hold",
        f"{units(locked, 6)} USDC locked for {units(outstanding)} tUSD; "
        f"{units(supply)} canonical TAO backed by {units(reserve)} TAO",
    )


async def main() -> None:
    async with client() as chain:
        rig = Rig(chain)
        chutes, lium = rig.markets
        first_order = rig.spoke.next_order()
        coin_before = rig.spoke.native_balance(rig.spoke.portal)
        start = await rig.transport()
        rig.spoke.mint_stable(USER_KEY, USER, 1_000 * USDC)
        show("faucet", f"1,000 USDC for {USER}")

        await buy_and_sell_alpha(rig, chutes)
        await buy_and_sell_tao(rig)
        await buy_credits(rig, lium)
        await refund(rig, chutes)
        await leave_from_bittensor(rig)
        await who_paid(rig, first_order, coin_before, start)
        await a_charge_that_is_not_paid_for(rig)
        await no_order_without_a_slot(rig)
        await a_payment_that_the_spoke_cannot_make(rig)
        await a_message_that_the_gateway_cannot_hand_over(rig)
        await the_limits_of_the_chain(rig, chutes)
        await a_contract_wallet_pays(rig, lium)
        await a_validator_basket(rig)
        await invariants(rig)
    show("passed")


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except (AssertionError, TimeoutError) as error:
        sys.exit(f"[e2e] FAILED: {error!r}")
