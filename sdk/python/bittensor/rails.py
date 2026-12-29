"""The canonical rails on other chains: where a spoke's contracts are, and how to call them.

The hub of the rails is on Bittensor and is reached like any pallet. A *spoke* is
another chain with a vault that locks a stablecoin and a portal that sends orders to
the hub. This module holds the spokes that are live and the ABI encodings of the few
calls a client makes on one, so the CLI needs no web3 dependency.
"""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Optional

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_utils import keccak, to_checksum_address

from .evm.addresses import is_h160, ss58_to_pubkey

# What an order asks for, as the contracts number it (`Wire.sol`).
TO_STABLE, TO_TAO, TO_ALPHA, TO_CREDITS, TO_NATIVE_TUSD, TO_NATIVE_TAO, TO_BASKET = range(7)

# The assets of a spoke, as the contracts number them, by the names a record uses.
_ASSETS = ("stable", "tao", "alpha", "basket")

# Units: the hub and the canonical tokens count in 9 decimals.
HUB_DECIMALS = 9

_DESTINATION = "(uint8,uint16,bytes32,address)"
_ZERO_ADDRESS = "0x" + "00" * 20

_ORDER_SENT = keccak(
    text=f"OrderSent(uint64,address,uint8,uint16,uint64,{_DESTINATION},uint64,uint64)"
)
_CREDITED = keccak(text="Credited(uint64,address,uint8,uint16,uint64,bool,uint64,bool)")
# The portal emits it after `Credited` when the recipient is AML-listed: nothing was paid.
_FROZEN = keccak(text="Frozen(uint64,address,uint8,uint16,uint64)")


@dataclass(frozen=True)
class Coin:
    """A stablecoin that a spoke's vault takes and pays. ``number`` is its place in the
    vault's list, from one: what an order names it by."""

    symbol: str
    address: str
    decimals: int
    number: int

    def to_hub(self, units: int) -> int:
        """``units`` of the coin as dollars with the hub's 9 decimals, rounded down: the
        vault keeps what is below a billionth of a dollar."""
        if self.decimals <= HUB_DECIMALS:
            return units * 10 ** (HUB_DECIMALS - self.decimals)
        return units // 10 ** (self.decimals - HUB_DECIMALS)

    def from_hub(self, amount: int) -> int:
        """Dollars with 9 decimals as units of the coin, rounded down."""
        if self.decimals <= HUB_DECIMALS:
            return amount // 10 ** (HUB_DECIMALS - self.decimals)
        return amount * 10 ** (self.decimals - HUB_DECIMALS)


@dataclass(frozen=True)
class Spoke:
    """One chain's side of the rails."""

    name: str
    # The id the hub knows this spoke's portal by.
    bridge: int
    chain_id: int
    rpc_url: str
    vault: str
    portal: str
    # The stablecoins that the vault takes, in the vault's order. The first is its default.
    coins: tuple[Coin, ...]

    @property
    def stable(self) -> str:
        return self.coins[0].address

    @property
    def stable_symbol(self) -> str:
        return self.coins[0].symbol

    @property
    def stable_decimals(self) -> int:
        return self.coins[0].decimals

    def coin(self, symbol: Optional[str]) -> Coin:
        """The coin called ``symbol``, or the vault's default."""
        if symbol is None:
            return self.coins[0]
        for coin in self.coins:
            if coin.symbol.lower() == symbol.strip().lower():
                return coin
        raise ValueError(
            f"{self.name} takes no coin {symbol!r}; one of "
            + ", ".join(coin.symbol for coin in self.coins)
        )

    def coin_at(self, address: str) -> Optional[Coin]:
        """The coin at ``address``, if the vault takes it."""
        for coin in self.coins:
            if coin.address.lower() == address.lower():
                return coin
        return None


# The spokes that are live, by name. A spoke enters this table when its vault and portal
# are deployed and the hub has enabled its bridge.
SPOKES: dict[str, Spoke] = {}


def _coins(entry: dict) -> tuple[Coin, ...]:
    """The coins of a manifest's spoke: a list under ``coins``, or the one ``stable``."""
    listed = entry.get("coins") or [
        {
            "symbol": entry.get("stableSymbol", "USDC"),
            "address": entry["stable"],
            "decimals": entry.get("stableDecimals", 6),
        }
    ]
    return tuple(
        Coin(
            symbol=coin["symbol"],
            address=to_checksum_address(coin["address"]),
            decimals=int(coin["decimals"]),
            number=index + 1,
        )
        for index, coin in enumerate(listed)
    )


def load_spoke(name: Optional[str] = None, manifest: Optional[str] = None) -> Spoke:
    """The spoke called ``name``.

    A manifest is a JSON file that lists spokes: for each, its bridge, chain id, RPC,
    vault, portal and the coins that the vault takes (``coins``: symbol, address and
    decimals, in the vault's order). ``BT_RAILS_MANIFEST`` names one too. Without a
    manifest the spoke comes from :data:`SPOKES`.
    """
    path = manifest or os.getenv("BT_RAILS_MANIFEST")
    if path:
        entries = json.loads(Path(path).expanduser().read_text())["spokes"]
        spokes = {
            key: Spoke(
                name=key,
                bridge=int(entry["bridge"]),
                chain_id=int(entry["chainId"]),
                rpc_url=entry["rpcUrl"],
                vault=entry["vault"],
                portal=entry["portal"],
                coins=_coins(entry),
            )
            for key, entry in entries.items()
        }
    else:
        spokes = SPOKES
    if not spokes:
        raise ValueError(
            "the rails are not live on a public chain yet; point --manifest (or "
            "BT_RAILS_MANIFEST) at a rig's manifest.json"
        )
    if name is None:
        if len(spokes) > 1:
            raise ValueError(f"name the spoke with --spoke: one of {sorted(spokes)}")
        return next(iter(spokes.values()))
    try:
        return spokes[name]
    except KeyError:
        raise ValueError(f"unknown spoke {name!r}; known: {sorted(spokes)}") from None


# ---------------------------------------------------------------- destinations


def _recipient(address: str) -> str:
    """A 0x address that can be paid. The portal refuses an order for the zero address:
    the hub would settle it, and a token cannot be minted there."""
    if not is_h160(address):
        raise ValueError(f"not a 0x address of 20 bytes: {address!r}")
    if int(address, 16) == 0:
        raise ValueError("the zero address cannot receive")
    return address


def _padded(address: str) -> bytes:
    return bytes(12) + bytes.fromhex(_recipient(address)[2:])


def _account(ss58: str) -> bytes:
    return bytes.fromhex(ss58_to_pubkey(ss58)[2:])


@dataclass(frozen=True)
class Destination:
    """What an order asks for, in the two shapes a client needs: the tuple the spoke's
    contracts take, and the value the hub's runtime API takes."""

    kind: int
    netuid: int
    recipient: bytes
    beneficiary: str
    hub: Any

    @property
    def evm(self) -> tuple:
        return (self.kind, self.netuid, self.recipient, to_checksum_address(self.beneficiary))


def to_stable(to: str, coin: int = 0) -> Destination:
    """The stablecoin, paid to ``to`` in the vault's coin number ``coin`` (from one), or for
    0 in the coin that ``to`` chose at the vault (``Vault.setPayoutToken``)."""
    return Destination(
        TO_STABLE, coin, _padded(to), _ZERO_ADDRESS, {"Stable": {"to": to, "coin": coin}}
    )


def to_tao(to: str) -> Destination:
    return Destination(TO_TAO, 0, _padded(to), _ZERO_ADDRESS, {"Tao": {"to": to}})


def to_alpha(netuid: int, to: str) -> Destination:
    return Destination(
        TO_ALPHA, netuid, _padded(to), _ZERO_ADDRESS, {"Alpha": {"netuid": netuid, "to": to}}
    )


def to_credits(netuid: int, service_ss58: str, beneficiary: str) -> Destination:
    return Destination(
        TO_CREDITS,
        netuid,
        _account(service_ss58),
        _recipient(beneficiary),
        {"Credits": {"netuid": netuid, "service": service_ss58, "beneficiary": beneficiary}},
    )


def to_basket(basket: int, to: str) -> Destination:
    """The token of the validator basket ``basket``, minted to ``to`` on the spoke."""
    return Destination(
        TO_BASKET, basket, _padded(to), _ZERO_ADDRESS, {"Basket": {"basket": basket, "to": to}}
    )


def to_native_tusd(account_ss58: str) -> Destination:
    return Destination(
        TO_NATIVE_TUSD,
        0,
        _account(account_ss58),
        _ZERO_ADDRESS,
        {"NativeTusd": {"to": account_ss58}},
    )


def to_native_tao(account_ss58: str) -> Destination:
    return Destination(
        TO_NATIVE_TAO, 0, _account(account_ss58), _ZERO_ADDRESS, {"NativeTao": {"to": account_ss58}}
    )


# ---------------------------------------------------------------- calls on a spoke


def _call(signature: str, types: list[str], values: list) -> str:
    return "0x" + (keccak(text=signature)[:4] + abi_encode(types, values)).hex()


def encode_approve(spender: str, amount: int) -> str:
    """``stable.approve(spender, amount)``."""
    return _call(
        "approve(address,uint256)",
        ["address", "uint256"],
        [to_checksum_address(spender), amount],
    )


def encode_allowance(owner: str, spender: str) -> str:
    return _call(
        "allowance(address,address)",
        ["address", "address"],
        [to_checksum_address(owner), to_checksum_address(spender)],
    )


def encode_balance_of(holder: str) -> str:
    return _call("balanceOf(address)", ["address"], [to_checksum_address(holder)])


def encode_deposit(
    token: str, amount: int, destination: Destination, min_out: int, deadline: int
) -> str:
    """``vault.deposit(token, amount, destination, minOut, deadline)``: ``amount`` in the
    units of the stablecoin ``token``, ``min_out`` in the hub's 9 decimals, ``deadline`` in
    Unix seconds. The call takes no coin: the protocol pays the transport."""
    return _call(
        f"deposit(address,uint256,{_DESTINATION},uint64,uint64)",
        ["address", "uint256", _DESTINATION, "uint64", "uint64"],
        [to_checksum_address(token), amount, destination.evm, min_out, deadline],
    )


def encode_set_payout_token(token: str) -> str:
    """``vault.setPayoutToken(token)``: the coin that the vault pays the caller in when an
    order names none."""
    return _call("setPayoutToken(address)", ["address"], [to_checksum_address(token)])


def encode_payout_of(to: str) -> str:
    """``vault.payoutOf(to)``: the coin that the vault pays ``to`` in when an order names
    none."""
    return _call("payoutOf(address)", ["address"], [to_checksum_address(to)])


def encode_sell(amount: int, destination: Destination, min_out: int, deadline: int) -> str:
    """``token.sell(amount, destination, minOut, deadline)`` on a canonical token."""
    return _call(
        f"sell(uint64,{_DESTINATION},uint64,uint64)",
        ["uint64", _DESTINATION, "uint64", "uint64"],
        [amount, destination.evm, min_out, deadline],
    )


def encode_owed(to: str) -> str:
    """``Portal.owed``: the stablecoin the hub told the portal to pay ``to`` that the
    vault has not released yet, in dollars with 9 decimals, all coins together."""
    return _call("owed(address)", ["address"], [to_checksum_address(to)])


def encode_is_sanctioned(account: str) -> str:
    """``Portal.isSanctioned``: whether the portal's AML oracle lists ``account``."""
    return _call("isSanctioned(address)", ["address"], [to_checksum_address(account)])


def encode_owed_in(to: str, coin: int) -> str:
    """``Portal.owedIn``: what of it is owed in coin number ``coin``: 0 for the coin that
    ``to`` chose at the vault, 1.. for the vault's coins."""
    return _call("owedIn(address,uint16)", ["address", "uint16"], [to_checksum_address(to), coin])


def encode_claim(to: str, coin: int) -> str:
    """``Portal.claim``: have the vault release what its allowance covers of what ``to``
    is owed in ``coin``. The stablecoin goes to ``to``, whoever calls."""
    return _call("claim(address,uint16)", ["address", "uint16"], [to_checksum_address(to), coin])


def encode_deposit_bounds(destination: Destination) -> str:
    """``Portal.depositBounds``: the least and the most dollars, with the hub's 9
    decimals, that a deposit for ``destination`` can lock now under the portal's copy of the
    chain's limits. The most is zero while the portal takes no order."""
    return _call(f"depositBounds({_DESTINATION})", [_DESTINATION], [destination.evm])


def decode_deposit_bounds(result: str) -> tuple[int, int]:
    least, most = abi_decode(["uint256", "uint256"], bytes.fromhex(result[2:]))
    return least, most


def encode_order_slots() -> str:
    """``Portal.orderSlots``: how many more orders the portal can take now. The hub gives
    a slot for each order that it has set aside the means to answer."""
    return _call("orderSlots()", [], [])


def encode_order_limit() -> str:
    """``Portal.orderLimit``: the portal takes the orders whose number is below it. The
    highest limit that a message of the hub has brought the portal."""
    return _call("orderLimit()", [], [])


def encode_tao_token() -> str:
    return _call("tao()", [], [])


def encode_alpha_token(netuid: int) -> str:
    return _call("alphaTokens(uint16)", ["uint16"], [netuid])


def encode_basket_token(basket: int) -> str:
    return _call("basketTokens(uint16)", ["uint16"], [basket])


def decode_uint(result: str) -> int:
    return int(result, 16) if result not in ("0x", "") else 0


def decode_address(result: str) -> str:
    return to_checksum_address("0x" + result[-40:])


def order_nonce(receipt: dict, portal: str) -> Optional[int]:
    """The nonce of the order a deposit or a sale sent, from the transaction's receipt."""
    for log in receipt.get("logs", []):
        topics = log.get("topics", [])
        if (
            log.get("address", "").lower() == portal.lower()
            and topics
            and bytes.fromhex(topics[0][2:]) == _ORDER_SENT
        ):
            return int(topics[1], 16)
    return None


def credited_filter(
    portal: str, order: int, from_block: int, to_block: Optional[int] = None
) -> dict:
    """The ``eth_getLogs`` filter for the portal's answers to ``order``."""
    return {
        "address": portal,
        "fromBlock": hex(from_block),
        "toBlock": "latest" if to_block is None else hex(to_block),
        "topics": ["0x" + _CREDITED.hex(), None, None, "0x" + order.to_bytes(32, "big").hex()],
    }


def order_sent_filter(portal: str, order: int, from_block: int, to_block: int) -> dict:
    """The ``eth_getLogs`` filter for the portal's event that sent ``order``."""
    return {
        "address": portal,
        "fromBlock": hex(from_block),
        "toBlock": hex(to_block),
        "topics": ["0x" + _ORDER_SENT.hex(), "0x" + order.to_bytes(32, "big").hex()],
    }


# What an order delivers on Bittensor, with no answer on the spoke, by destination kind.
PAID_ON_HUB = {TO_CREDITS: "credits", TO_NATIVE_TUSD: "tUSD", TO_NATIVE_TAO: "TAO"}


def order_destination_kind(log: dict) -> int:
    """The destination kind of an ``OrderSent`` log."""
    (_source, _netuid, _amount, destination, _min_out, _deadline) = abi_decode(
        ["uint8", "uint16", "uint64", _DESTINATION, "uint64", "uint64"],
        bytes.fromhex(log["data"][2:]),
    )
    return int(destination[0])


def frozen_in(receipt: dict, portal: str, nonce: int) -> bool:
    """Whether the transaction of ``receipt`` froze the portal's credit ``nonce``: the
    recipient is listed by an AML oracle, and its ``Credited`` log paid nothing."""
    topic = "0x" + _FROZEN.hex()
    want = "0x" + nonce.to_bytes(32, "big").hex()
    return any(
        str(log.get("address", "")).lower() == portal.lower()
        and len(log.get("topics", [])) > 1
        and str(log["topics"][0]).lower() == topic
        and str(log["topics"][1]).lower() == want
        for log in receipt.get("logs", [])
    )


def decode_credited(log: dict) -> dict:
    """A ``Credited`` log of the portal as a record."""
    asset, netuid, amount, answers_order, refund = abi_decode(
        ["uint8", "uint16", "uint64", "bool", "bool"], bytes.fromhex(log["data"][2:])
    )
    return {
        "nonce": int(log["topics"][1], 16),
        "to": decode_address(log["topics"][2]),
        "asset": _ASSETS[asset] if asset < len(_ASSETS) else f"asset {asset}",
        # The subnet of an alpha token. For a basket token the same field of the log
        # carries the basket's id.
        "netuid": netuid if asset == 2 else None,
        "basket": netuid if asset == 3 else None,
        "amount": amount,
        "answers_order": answers_order,
        "order": int(log["topics"][3], 16),
        "refund": refund,
        "tx_hash": log.get("transactionHash"),
    }
