"""The rails' contracts on a spoke: what the rig's scripts and the pilot's scripts read
from them, and the transactions that they send to them.

Nothing here knows which chain the spoke is: the caller gives the addresses and the RPC
endpoint.
"""

from __future__ import annotations

import time
from typing import Optional

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_account import Account
from eth_utils import keccak

from bittensor import rails
from bittensor.evm.rpc import EvmRpc
from bittensor.evm.transactions import prepare_transaction, send_transaction

# The fields of the portal's `Wire.Limits`, in order. The portal has every limit of the
# hub but the cap of a basket: it cannot value a basket's shares.
LIMIT_FIELDS = (
    "escrow_cap",
    "per_message",
    "chain_hourly",
    "netuid_hourly",
    "min_deposit",
    "basket_hourly",
)


def calldata(signature: str, types: list[str], values: list) -> str:
    """The data of a call to the function `signature`."""
    return "0x" + (keccak(text=signature)[:4] + abi_encode(types, values)).hex()


def send(rpc: EvmRpc, key: str, to: str, data: str, value: int = 0) -> dict:
    """Signs and sends a transaction, waits for it, and returns its receipt."""
    account = Account.from_key(key)
    preview = prepare_transaction(rpc, account.address, to, value_wei=value, data=data)
    result = send_transaction(rpc, account, preview)
    if not result.get("success"):
        raise RuntimeError(f"transaction to {to} reverted: {result}")
    return rpc.call("eth_getTransactionReceipt", [result["tx_hash"]])


class Spoke:
    """The rails' contracts on a spoke, and the calls that the scripts make of them."""

    def __init__(self, addresses: dict, rpc_url: str):
        self.rpc = EvmRpc(rpc_url, timeout=60.0)
        self.vault = addresses["vault"]
        self.portal = addresses["portal"]
        self.stable = addresses["stable"]
        self.tao = addresses["tao"]

    def call(self, to: str, signature: str, types: list[str], values: list) -> str:
        return self.rpc.eth_call({"to": to, "data": calldata(signature, types, values)})

    def send(self, key: str, to: str, data: str, value: int = 0) -> dict:
        return send(self.rpc, key, to, data, value)

    def next_order(self) -> int:
        """The number the portal gives its next order."""
        return rails.decode_uint(self.call(self.portal, "nextOrder()", [], []))

    def order_slots(self) -> int:
        """How many more orders the portal can take now."""
        return rails.decode_uint(
            self.rpc.eth_call({"to": self.portal, "data": rails.encode_order_slots()})
        )

    def order_limit(self) -> int:
        """The portal takes the orders whose number is below this: the highest limit that
        a message of the hub has brought it."""
        return rails.decode_uint(
            self.rpc.eth_call({"to": self.portal, "data": rails.encode_order_limit()})
        )

    def limits(self) -> dict:
        """The limits that the portal applies to a deposit now: the hub's, under the
        portal's ceiling. In dollars with 9 decimals."""
        values = abi_decode(
            ["uint64"] * len(LIMIT_FIELDS),
            bytes.fromhex(self.call(self.portal, "limits()", [], [])[2:]),
        )
        return dict(zip(LIMIT_FIELDS, values))

    def limits_version(self) -> int:
        """The version of the hub's limits that the portal holds."""
        return rails.decode_uint(self.call(self.portal, "limitsVersion()", [], []))

    def deposit_bounds(self, destination: rails.Destination) -> tuple[int, int]:
        """The least and the most of the stablecoin that a deposit for `destination` can
        lock now, in the stablecoin's units."""
        return rails.decode_deposit_bounds(
            self.rpc.eth_call({"to": self.portal, "data": rails.encode_deposit_bounds(destination)})
        )

    def escrowed(self) -> int:
        """The stablecoin in escrow at the portal, in the stablecoin's units."""
        return rails.decode_uint(self.call(self.portal, "escrowed()", [], []))

    def native_balance(self, holder: str) -> int:
        return int(self.rpc.call("eth_getBalance", [holder, "latest"]), 16)

    def balance(self, token: str, holder: str) -> int:
        return rails.decode_uint(
            self.rpc.eth_call({"to": token, "data": rails.encode_balance_of(holder)})
        )

    def alpha_token(self, netuid: int) -> str:
        return rails.decode_address(
            self.rpc.eth_call({"to": self.portal, "data": rails.encode_alpha_token(netuid)})
        )

    def total_supply(self, token: str) -> int:
        return rails.decode_uint(self.call(token, "totalSupply()", [], []))

    def convert_to_assets(self, token: str, shares: int) -> int:
        """The alpha that `shares` of an alpha token are worth at the rate the token knows."""
        return rails.decode_uint(
            self.call(token, "convertToAssets(uint256)", ["uint256"], [shares])
        )

    def symbol(self, token: str) -> str:
        (symbol,) = abi_decode(["string"], bytes.fromhex(self.call(token, "symbol()", [], [])[2:]))
        return symbol

    def alpha_token_address(self, netuid: int) -> str:
        """Where the portal creates the alpha token of `netuid`."""
        return rails.decode_address(
            self.call(self.portal, "alphaTokenAddress(uint16)", ["uint16"], [netuid])
        )

    def basket_token(self, basket: int) -> str:
        """The token of the validator basket `basket`, or the zero address."""
        return rails.decode_address(
            self.rpc.eth_call({"to": self.portal, "data": rails.encode_basket_token(basket)})
        )

    def basket_code(self) -> str:
        """The code from which the portal clones basket tokens."""
        return rails.decode_address(self.call(self.portal, "basketCode()", [], []))

    def basket_token_address(self, basket: int) -> str:
        """Where the portal creates the token of the validator basket `basket`."""
        return rails.decode_address(
            self.call(self.portal, "basketTokenAddress(uint16)", ["uint16"], [basket])
        )

    def deposit(
        self,
        key: str,
        amount: int,
        destination: rails.Destination,
        *,
        min_out: int = 0,
        deadline: Optional[int] = None,
    ) -> int:
        """Deposits `amount` of the stablecoin for `destination`. Returns the order's nonce."""
        owner = Account.from_key(key).address
        allowance = rails.decode_uint(
            self.rpc.eth_call(
                {"to": self.stable, "data": rails.encode_allowance(owner, self.vault)}
            )
        )
        if allowance < amount:
            self.send(key, self.stable, rails.encode_approve(self.vault, 2**256 - 1))
        receipt = self.send(
            key,
            self.vault,
            rails.encode_deposit(
                amount, destination, min_out, deadline or int(time.time()) + 3_600
            ),
        )
        nonce = rails.order_nonce(receipt, self.portal)
        assert nonce is not None, "the deposit sent no order"
        return nonce

    def sell(
        self,
        key: str,
        token: str,
        amount: int,
        destination: rails.Destination,
        *,
        min_out: int = 0,
    ) -> int:
        """Sells `amount` of a canonical token for `destination`. Returns the order's nonce."""
        receipt = self.send(
            key,
            token,
            rails.encode_sell(amount, destination, min_out, int(time.time()) + 3_600),
        )
        nonce = rails.order_nonce(receipt, self.portal)
        assert nonce is not None, "the sale sent no order"
        return nonce

    def code(self, address: str) -> str:
        return self.rpc.call("eth_getCode", [address, "latest"])

    def answers(self, order: int, from_block: int = 0) -> list[dict]:
        """The portal's payments in answer to `order`, in the blocks from `from_block`
        on. A public endpoint answers for a limited number of blocks: name the block
        of the order."""
        logs = self.rpc.call("eth_getLogs", [rails.credited_filter(self.portal, order, from_block)])
        return [answer for answer in map(rails.decode_credited, logs) if answer["answers_order"]]
