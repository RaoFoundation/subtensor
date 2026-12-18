"""Deploys the Base side of the bridge to Base Sepolia (chain 84532), or rehearses it on a fork.

    base_sepolia.py --keys ~/.rails-testnet/keys.json --fork   # a local fork: anvil gives coin
    base_sepolia.py --keys ~/.rails-testnet/keys.json          # the network: the deployer pays

The keys file names eleven test accounts, each `{"address": ..., "private_key": ...}`:

- `deployer` deploys.
- `admin-multisig-owner-1` to `-3` own a 2-of-3 Safe. The Safe proposes and executes
  through a timelock, and the timelock owns the portal and the vault's settings.
- `pause-guardian` can pause, and nothing else.
- `relayer-1` and `relayer-2` deliver messages. They hold only gas.
- `bridge-signer-1` to `-4` are the signers of the security module. A message needs three
  of the four: more than two thirds.

Nothing here prints a key or puts one in a command line. The keys are test keys: never
use them on a network with real funds.

On Base Sepolia the deployer needs 0.05 ETH. It pays the gas of the deployment, and it
gives the guardian, the two relayers and the four signers the gas that they need
(0.02 ETH in all) and the portal its coin for the transport (0.001 ETH).

What it does:

1. creates the Safe and the security module (`messageIdMultisigIsm`) with Hyperlane's and
   Safe's factories on Base Sepolia;
2. deploys the timelock, the vault and the portal with `DeploySpoke.s.sol`, with the
   Mailbox's merkle tree hook as the portal's hook, so that an order costs no interchain
   gas;
3. sends the portal coin for the transport's charge;
4. with `--fork`, checks the deployment end to end against the forked contracts. No hub
   answers a fork, so the script plays the hub: it writes the hub's messages, three bridge
   signers sign them, and a relayer delivers them through Base Sepolia's Mailbox.

The timelock's delay is 600 seconds here (`--timelock-delay`), so that a test does not
wait two days. Production uses 48 hours.
"""

from __future__ import annotations

import argparse
import json
import os
import secrets
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_account import Account
from eth_account.messages import encode_defunct
from eth_utils import keccak, to_checksum_address

from bittensor.evm.rpc import EvmRpc
from bittensor.evm.transactions import prepare_transaction, send_transaction

CHAIN_ID = 84532
PUBLIC_RPC = "https://sepolia.base.org"
FORK_RPC = "http://127.0.0.1:8547"
CONTRACTS = Path(__file__).resolve().parents[3] / "contracts" / "evm"

# Hyperlane on Base Sepolia (github.com/hyperlane-xyz/hyperlane-registry, basesepolia).
MAILBOX = "0x6966b0E55883d49BFB24539356a2f8A673E02039"
MERKLE_TREE_HOOK = "0x86fb9F1c124fB20ff130C41a79a432F770f67AFD"
MESSAGE_ID_MULTISIG_ISM_FACTORY = "0xfc6e546510dC9d76057F1f76633FCFfC188CB213"
# Safe 1.4.1 on Base Sepolia (github.com/safe-global/safe-deployments).
SAFE_PROXY_FACTORY = "0x4e1DCf7AD4e460CfD30791CCC4F9c8a4f820ec67"
SAFE_SINGLETON = "0x29fcB43b46531BcA003ddC8FCB67FFE91900C762"
SAFE_FALLBACK_HANDLER = "0xfd0732Dc9E303f09fCEf3a7388Ad10A83459Ec99"

SIGNERS = [f"bridge-signer-{number}" for number in range(1, 5)]
OWNERS = [f"admin-multisig-owner-{number}" for number in range(1, 4)]
# More than two thirds of four signers, and two of three owners.
SIGNER_THRESHOLD = 3
OWNER_THRESHOLD = 2

USDC = 10**6
DOLLAR = 10**9
ETHER = 10**18
# What the deployer gives each account that sends transactions, for its gas.
GAS = {
    "pause-guardian": ETHER // 500,
    "relayer-1": ETHER // 200,
    "relayer-2": ETHER // 200,
    **{name: ETHER // 500 for name in SIGNERS},
}
# What the portal holds to pay the transport's charge for its orders.
TRANSPORT_FUND = ETHER // 1_000
# What the deployer needs: the coin that it gives out, and the gas of the deployment.
NEEDED = ETHER // 20
ZERO = "0x" + "00" * 20
PROXY_CREATION = keccak(text="ProxyCreation(address,address)")
ORDER_SENT = keccak(
    text="OrderSent(uint64,address,uint8,uint16,uint64,(uint8,uint16,bytes32,address),uint64,uint64,bytes32)"
)


def say(text: str) -> None:
    print(f"[base-sepolia] {text}", flush=True)


def selector(signature: str) -> bytes:
    return keccak(text=signature)[:4]


def calldata(signature: str, types: list[str], values: list) -> str:
    return "0x" + (selector(signature) + abi_encode(types, values)).hex()


class Chain:
    """One EVM chain and the test accounts on it."""

    def __init__(self, url: str, keys: dict):
        self.rpc = EvmRpc(url, timeout=120.0)
        self.keys = keys

    def address(self, name: str) -> str:
        return to_checksum_address(self.keys[name]["address"])

    def account(self, name: str):
        return Account.from_key(self.keys[name]["private_key"])

    def call(self, to: str, signature: str, types: list[str], values: list) -> bytes:
        result = self.rpc.eth_call({"to": to, "data": calldata(signature, types, values)})
        return bytes.fromhex(result[2:])

    def read(self, to: str, signature: str, types: list[str], values: list, out: list[str]):
        decoded = abi_decode(out, self.call(to, signature, types, values))
        return decoded[0] if len(decoded) == 1 else decoded

    def send(self, name: str, to: str, data: str = "0x", value: int = 0) -> dict:
        """Signs a transaction as the account `name`, sends it and returns its receipt."""
        account = self.account(name)
        preview = prepare_transaction(self.rpc, account.address, to, value_wei=value, data=data)
        result = send_transaction(self.rpc, account, preview)
        if not result.get("success"):
            raise RuntimeError(f"{name}'s transaction to {to} reverted: {result.get('error')}")
        return self.rpc.call("eth_getTransactionReceipt", [result["tx_hash"]])

    def refused(self, sender: str, to: str, data: str) -> bool:
        """Whether the chain would revert a call of `to` by `sender`: an account of the
        keys file by its name, or any address."""
        origin = self.address(sender) if sender in self.keys else sender
        try:
            self.rpc.eth_call({"from": origin, "to": to, "data": data})
        except Exception:  # any refusal of the node is a revert here
            return True
        return False

    def balance(self, holder: str) -> int:
        return int(self.rpc.call("eth_getBalance", [holder, "latest"]), 16)

    def code(self, address: str) -> bytes:
        return bytes.fromhex(self.rpc.call("eth_getCode", [address, "latest"])[2:])


def load_keys(path: Path) -> dict:
    """The accounts of the keys file. Fails if an address is not its key's."""
    keys = json.loads(path.read_text())["keys"]
    needed = ["deployer", "pause-guardian", "relayer-1", "relayer-2", *OWNERS, *SIGNERS]
    for name in needed:
        entry = keys.get(name)
        if entry is None:
            raise SystemExit(f"the keys file has no account {name}")
        derived = Account.from_key(entry["private_key"]).address
        if derived.lower() != entry["address"].lower():
            raise SystemExit(f"the address of {name} is not the address of its key")
    return {name: keys[name] for name in needed}


# ---------------------------------------------------------------- the deployment


def create_safe(chain: Chain) -> str:
    """A Safe of the three owners with a threshold of two. Returns its address."""
    owners = [chain.address(name) for name in OWNERS]
    setup = selector("setup(address[],uint256,address,bytes,address,address,uint256,address)")
    setup += abi_encode(
        ["address[]", "uint256", "address", "bytes", "address", "address", "uint256", "address"],
        [owners, OWNER_THRESHOLD, ZERO, b"", SAFE_FALLBACK_HANDLER, ZERO, 0, ZERO],
    )
    receipt = chain.send(
        "deployer",
        SAFE_PROXY_FACTORY,
        calldata(
            "createProxyWithNonce(address,bytes,uint256)",
            ["address", "bytes", "uint256"],
            [SAFE_SINGLETON, setup, secrets.randbits(64)],
        ),
    )
    for log in receipt["logs"]:
        if bytes.fromhex(log["topics"][0][2:]) == PROXY_CREATION:
            safe = to_checksum_address("0x" + log["topics"][1][-40:])
            assert chain.read(safe, "getThreshold()", [], [], ["uint256"]) == OWNER_THRESHOLD
            held = chain.read(safe, "getOwners()", [], [], ["address[]"])
            assert sorted(o.lower() for o in held) == sorted(o.lower() for o in owners)
            return safe
    raise RuntimeError("the Safe's factory created no proxy")


def create_security_module(chain: Chain) -> tuple[str, list[str]]:
    """The multisig module of the four bridge signers with a threshold of three.

    Returns its address and the signers in the order that the module keeps them: the
    signatures of a message go in that order.
    """
    signers = sorted((chain.address(name) for name in SIGNERS), key=lambda a: int(a, 16))
    arguments = (["address[]", "uint8"], [signers, SIGNER_THRESHOLD])
    module = to_checksum_address(
        chain.read(
            MESSAGE_ID_MULTISIG_ISM_FACTORY, "getAddress(address[],uint8)", *arguments, ["address"]
        )
    )
    if not chain.code(module):
        chain.send(
            "deployer",
            MESSAGE_ID_MULTISIG_ISM_FACTORY,
            calldata("deploy(address[],uint8)", *arguments),
        )
    validators, threshold = chain.read(
        module, "validatorsAndThreshold(bytes)", ["bytes"], [b""], ["address[]", "uint8"]
    )
    assert [v.lower() for v in validators] == [s.lower() for s in signers], validators
    assert threshold == SIGNER_THRESHOLD
    return module, signers


def deploy_spoke(chain: Chain, url: str, settings: dict, output: str) -> dict:
    """Runs `DeploySpoke.s.sol` as the deployer. The key reaches forge in a keystore file
    that exists for this call only: it is in no command line and no log."""
    with tempfile.TemporaryDirectory() as directory:
        os.chmod(directory, 0o700)
        password = secrets.token_hex(16)
        keystore = Path(directory) / "deployer.json"
        keystore.write_text(json.dumps(chain.account("deployer").encrypt(password)))
        password_file = Path(directory) / "password"
        password_file.write_text(password)
        for file in (keystore, password_file):
            os.chmod(file, 0o600)
        command = [
            "forge", "script", "script/DeploySpoke.s.sol:DeploySpoke",
            "--rpc-url", url, "--keystore", str(keystore),
            "--password-file", str(password_file), "--broadcast", "--slow",
        ]  # fmt: skip
        environment = {**os.environ, **{name: str(value) for name, value in settings.items()}}
        environment["OUTPUT"] = output
        result = subprocess.run(
            command, cwd=CONTRACTS, env=environment, capture_output=True, text=True, check=False
        )
    if result.returncode != 0:
        raise RuntimeError(
            f"the spoke did not deploy:\n{result.stdout[-3000:]}\n{result.stderr[-3000:]}"
        )
    return json.loads((CONTRACTS / "deployments" / output).read_text())


# ---------------------------------------------------------------- the hub's part, on a fork


def hub_message(nonce: int, origin: int, gateway: str, recipient: str, body: bytes) -> bytes:
    """A message of Hyperlane's Mailbox, version 3, from the gateway on the hub to
    `recipient` on Base Sepolia."""
    padded = lambda address: bytes(12) + bytes.fromhex(address[2:])  # noqa: E731
    return (
        (3).to_bytes(1, "big")
        + nonce.to_bytes(4, "big")
        + origin.to_bytes(4, "big")
        + padded(gateway)
        + CHAIN_ID.to_bytes(4, "big")
        + padded(recipient)
        + body
    )


def signed_metadata(chain: Chain, message: bytes, origin: int, signers: list[str], count: int):
    """The metadata of `messageIdMultisigIsm` for `message`, signed by the first `count`
    signers of the module's list: the origin's merkle tree hook, a root, an index, and
    the signatures in the order of the list."""
    hook = bytes(12) + bytes.fromhex(MERKLE_TREE_HOOK[2:])
    root = keccak(b"a checkpoint of the hub")
    index = int.from_bytes(message[1:5], "big")
    domain = keccak(origin.to_bytes(4, "big") + hook + b"HYPERLANE")
    checkpoint = keccak(domain + root + index.to_bytes(4, "big") + keccak(message))
    by_address = {chain.address(name).lower(): name for name in SIGNERS}
    signatures = b""
    for signer in signers[:count]:
        signed = chain.account(by_address[signer.lower()]).sign_message(
            encode_defunct(primitive=checkpoint)
        )
        signatures += signed.signature
    return hook + root + index.to_bytes(4, "big") + signatures


class Hub:
    """Plays the hub against a fork: writes its messages and has them delivered."""

    def __init__(self, chain: Chain, origin: int, gateway: str, portal: str, signers: list[str]):
        self.chain, self.origin, self.gateway = chain, origin, gateway
        self.portal, self.signers = portal, signers
        self.nonce = 0

    def process(self, body: bytes, signatures: int = SIGNER_THRESHOLD) -> str:
        """The call of `Mailbox.process` for a message of the hub with `body`."""
        message = hub_message(self.nonce, self.origin, self.gateway, self.portal, body)
        metadata = signed_metadata(self.chain, message, self.origin, self.signers, signatures)
        return calldata("process(bytes,bytes)", ["bytes", "bytes"], [metadata, message])

    def deliver(self, body: bytes, relayer: str) -> None:
        """Three signers sign a message of the hub, and `relayer` delivers it."""
        self.chain.send(relayer, MAILBOX, self.process(body))
        self.nonce += 1

    def order_limit(self, limit: int) -> bytes:
        return abi_encode(["uint8", "uint64", "uint64"], [3, self.nonce, limit])

    def refund(self, order: int, to: str, units: int) -> bytes:
        """The hub could not settle `order`: the stablecoin returns to its payer."""
        return abi_encode(
            ["uint8", "uint64", "uint8", "uint16", "address", "uint64", "bool", "uint64", "bool",
             "uint128", "uint64"],
            [1, self.nonce, 0, 0, to, units, True, order, True, 0, 0],
        )  # fmt: skip


def safe_executes(chain: Chain, safe: str, to: str, data: str) -> None:
    """Two owners of the Safe sign a call of `to`, and the deployer sends it."""
    arguments = [to, 0, bytes.fromhex(data[2:]), 0, 0, 0, 0, ZERO, ZERO]
    types = ["address", "uint256", "bytes", "uint8", "uint256", "uint256", "uint256", "address",
             "address"]  # fmt: skip
    nonce = chain.read(safe, "nonce()", [], [], ["uint256"])
    digest = chain.read(
        safe,
        "getTransactionHash(address,uint256,bytes,uint8,uint256,uint256,uint256,address,address,uint256)",
        [*types, "uint256"],
        [*arguments, nonce],
        ["bytes32"],
    )
    # A Safe takes its owners' signatures in the order of their addresses.
    signing = sorted(OWNERS[:OWNER_THRESHOLD], key=lambda name: int(chain.address(name), 16))
    signatures = b"".join(
        bytes(chain.account(name).unsafe_sign_hash(digest).signature) for name in signing
    )
    chain.send(
        "deployer",
        safe,
        calldata(
            "execTransaction(address,uint256,bytes,uint8,uint256,uint256,uint256,address,address,bytes)",
            [*types, "bytes"],
            [*arguments, signatures],
        ),
    )


def through_the_timelock(
    chain: Chain, safe: str, timelock: str, target: str, data: str, delay: int
):
    """The Safe schedules a call of `target` at the timelock, the delay passes on the fork,
    and the Safe executes it."""
    types = ["address", "uint256", "bytes", "bytes32", "bytes32"]
    values = [target, 0, bytes.fromhex(data[2:]), bytes(32), keccak(os.urandom(32))]
    schedule = calldata(
        "schedule(address,uint256,bytes,bytes32,bytes32,uint256)",
        [*types, "uint256"],
        [*values, delay],
    )
    execute = calldata("execute(address,uint256,bytes,bytes32,bytes32)", types, values)
    safe_executes(chain, safe, timelock, schedule)
    # Before the delay has passed the timelock refuses the Safe too.
    assert chain.refused(safe, timelock, execute), "the timelock did not wait"
    chain.rpc.call("evm_increaseTime", [hex(delay + 1)])
    chain.rpc.call("evm_mine", [])
    safe_executes(chain, safe, timelock, execute)


def rehearse(chain: Chain, addresses: dict, safe: str, signers: list[str], settings: dict) -> None:
    """The deployment end to end on a fork, with this script as the hub."""
    portal, vault, stable = addresses["portal"], addresses["vault"], addresses["stable"]
    payer = chain.address("deployer")
    hub = Hub(chain, int(settings["HUB_DOMAIN"]), settings["GATEWAY"], portal, signers)
    destination = (1, 0, bytes(12) + bytes.fromhex(payer[2:]), ZERO)  # canonical TAO, to the payer
    deposit = calldata(
        "deposit(uint256,(uint8,uint16,bytes32,address),uint64,uint64)",
        ["uint256", "(uint8,uint16,bytes32,address)", "uint64", "uint64"],
        [100 * USDC, destination, 0, int(time.time()) + 3_600],
    )
    amount = (["address", "uint256"], [payer, 100 * USDC])
    chain.send("deployer", stable, calldata("mint(address,uint256)", *amount))
    allowance = (["address", "uint256"], [vault, 100 * USDC])
    chain.send("deployer", stable, calldata("approve(address,uint256)", *allowance))

    # 1. The portal takes no order before the hub has given it an order slot.
    assert chain.refused("deployer", vault, deposit), "the portal took an order without a slot"

    # 2. Two signers of four are not enough: the Mailbox refuses the hub's message.
    limit = hub.order_limit(16)
    assert chain.refused("relayer-1", MAILBOX, hub.process(limit, signatures=2))
    # Three are. A relayer delivers the hub's order limit, and the portal has its slots.
    hub.deliver(limit, "relayer-1")
    assert chain.read(portal, "orderLimit()", [], [], ["uint64"]) == 16
    say("3 of 4 bridge signers: the Mailbox took the hub's order limit; 2 of 4 it refused")

    # 3. A deposit takes USDC and no coin: its payer pays the gas of its own transaction,
    # and the portal pays the transport's charge.
    coin = chain.balance(payer)
    held = chain.balance(portal)
    fee = chain.read(portal, "transportFee()", [], [], ["uint256"])
    receipt = chain.send("deployer", vault, deposit)
    sent = chain.rpc.call("eth_getTransactionByHash", [receipt["transactionHash"]])
    assert int(sent["value"], 16) == 0, "the deposit sent coin"
    # The gas of the transaction, with the fee for its data on Ethereum.
    gas = int(receipt["gasUsed"], 16) * int(receipt["effectiveGasPrice"], 16)
    gas += int(receipt.get("l1Fee") or "0x0", 16)
    # A node can report a gas price that is a wei off what it charged.
    spent = coin - chain.balance(payer)
    assert abs(spent - gas) < 10**12, f"the deposit cost its payer {spent} wei for {gas} of gas"
    assert chain.balance(portal) == held - fee, "the portal did not pay the transport's charge"
    assert chain.read(stable, "balanceOf(address)", ["address"], [vault], ["uint256"]) == 100 * USDC
    assert chain.read(portal, "escrowed()", [], [], ["uint256"]) == 100 * USDC
    (order,) = [
        int(log["topics"][1], 16)
        for log in receipt["logs"]
        if bytes.fromhex(log["topics"][0][2:]) == ORDER_SENT
    ]
    say(
        f"a deposit of 100 USDC is order {order}: its payer paid gas only, and the "
        f"transport's fee was {fee} wei"
    )

    # 4. The hub refunds the order. A second relayer delivers it, and the USDC returns.
    hub.deliver(hub.refund(order, payer, 100 * DOLLAR), "relayer-2")
    assert chain.read(stable, "balanceOf(address)", ["address"], [payer], ["uint256"]) == 100 * USDC
    assert chain.read(portal, "escrowed()", [], [], ["uint256"]) == 0
    say("the hub's refund, signed by 3 of 4 and delivered by the second relayer, returned the USDC")

    # 5. The guardian pauses, and cannot resume. The Safe resumes through the timelock.
    chain.send("pause-guardian", portal, calldata("pause()", [], []))
    assert chain.refused("deployer", vault, deposit), "a paused portal took an order"
    unpause = calldata("unpause()", [], [])
    assert chain.refused("pause-guardian", portal, unpause), "the guardian resumed the portal"
    delay = int(settings["TIMELOCK_DELAY"])
    through_the_timelock(chain, safe, addresses["timelock"], portal, unpause, delay)
    assert not chain.read(portal, "paused()", [], [], ["bool"])
    say("the guardian paused; 2 of 3 owners resumed through the timelock, after its delay")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--keys", type=Path, required=True, help="The JSON file of the test keys.")
    parser.add_argument("--fork", action="store_true", help="Rehearse on a local fork.")
    parser.add_argument("--rpc-url", default=PUBLIC_RPC, help="Base Sepolia's RPC.")
    parser.add_argument(
        "--hub-domain", type=int, default=945, help="The transport domain of the hub."
    )
    parser.add_argument("--gateway", default="0x" + "9a" * 20, help="The gateway on the hub's EVM.")
    parser.add_argument(
        "--stable", default=None, help="The stablecoin. Default: a test token that anyone mints."
    )
    parser.add_argument(
        "--timelock-delay", type=int, default=600, help="Seconds. Production: 172800."
    )
    arguments = parser.parse_args()
    keys = load_keys(arguments.keys)

    anvil = None
    url = arguments.rpc_url
    if arguments.fork:
        anvil = subprocess.Popen(
            ["anvil", "--fork-url", arguments.rpc_url, "--port", FORK_RPC.rsplit(":", 1)[1],
             "--chain-id", str(CHAIN_ID), "--silent"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )  # fmt: skip
        url = FORK_RPC
    try:
        chain = Chain(url, keys)
        for _ in range(60):
            try:
                if chain.rpc.chain_id() == CHAIN_ID:
                    break
            except Exception:  # the fork is still starting
                time.sleep(1)
        else:
            raise SystemExit(f"{url} is not Base Sepolia")
        deployer = chain.address("deployer")
        if arguments.fork:
            chain.rpc.call("anvil_setBalance", [deployer, hex(ETHER)])
        elif chain.balance(deployer) < NEEDED:
            raise SystemExit(
                f"the deployer {deployer} needs {NEEDED / ETHER} ETH on Base Sepolia, and "
                f"holds {chain.balance(deployer) / ETHER}. Rehearse on a fork with --fork."
            )
        start = chain.balance(deployer)
        # The deployer gives the accounts that send transactions their gas: the guardian
        # pauses, the relayers deliver, and each signer announces where its signatures
        # are. The owners send nothing: they sign, and anyone sends for the Safe.
        for name, coin in GAS.items():
            if chain.balance(chain.address(name)) < coin:
                chain.send("deployer", chain.address(name), value=coin)

        safe = create_safe(chain)
        say(f"the admin multisig, a 2-of-3 Safe: {safe}")
        module, signers = create_security_module(chain)
        say(f"the security module, 3 of 4 bridge signers: {module}")
        settings = {
            "MAILBOX": MAILBOX,
            "HUB_DOMAIN": arguments.hub_domain,
            "GATEWAY": to_checksum_address(arguments.gateway),
            "MULTISIG": safe,
            "GUARDIAN": chain.address("pause-guardian"),
            "TIMELOCK_DELAY": arguments.timelock_delay,
            # The vault releases at most 5,000 USDC in an hour: the chain's hourly rate.
            "RELEASE_LIMIT": 5_000 * USDC,
            "RELEASE_PERIOD": 3_600,
            # The portal's ceiling is the limits that a chain starts with on the hub.
            "CEILING_ESCROW": 50_000,
            "CEILING_MESSAGE": 2_000,
            "CEILING_CHAIN_HOURLY": 5_000,
            "CEILING_NETUID_HOURLY": 2_000,
            "CEILING_BASKET_HOURLY": 2_000,
            "ISM": module,
            "HOOK": MERKLE_TREE_HOOK,
        }
        if arguments.stable:
            settings["STABLE"] = to_checksum_address(arguments.stable)
        output = "base-sepolia.fork.json" if arguments.fork else "base-sepolia.json"
        addresses = deploy_spoke(chain, url, settings, output)
        # The coin that pays the transport's charge for the portal's orders.
        chain.send("deployer", addresses["portal"], value=TRANSPORT_FUND)
        addresses.update({"safe": safe, "securityModule": module, "mailbox": MAILBOX})
        for name, address in sorted(addresses.items()):
            say(f"{name}: {address}")
        spent = (start - chain.balance(deployer)) / ETHER
        say(f"the deployer spent {spent:.6f} ETH: gas, and the coin that it gave out")
        if arguments.fork:
            rehearse(chain, addresses, safe, signers, settings)
            say("the rehearsal passed")
    finally:
        if anvil is not None:
            anvil.terminate()


if __name__ == "__main__":
    try:
        main()
    except (AssertionError, RuntimeError) as error:
        sys.exit(f"[base-sepolia] FAILED: {error}")
