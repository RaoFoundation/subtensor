"""What the pilot's scripts share: the settings, the key files, and what they do on an EVM
chain: send a transaction, deploy the transport, run a Foundry script, hand a contract
to its owner.

The pilot keeps its state in one directory outside the repository: `~/rails-pilot`, or
$PILOT_HOME. Its keys are there, one file for each account, and only the file's owner
can read them.
"""

from __future__ import annotations

import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace

import yaml
from eth_abi import decode as abi_decode
from eth_abi import encode as abi_encode
from eth_account import Account
from eth_account.signers.local import LocalAccount
from eth_utils import keccak, to_checksum_address
from spoke import Spoke

import bittensor as bt
from bittensor.evm.addresses import h160_to_ss58
from bittensor.evm.rpc import EvmRpc, EvmRpcError
from bittensor.evm.transactions import prepare_transaction, send_transaction
from bittensor.keyfiles import Keypair

try:
    import tomllib
except ModuleNotFoundError:  # Python 3.10
    import tomli as tomllib

PILOT = Path(__file__).resolve().parent
REPO = PILOT.parents[2]
CONTRACTS = REPO / "contracts" / "evm"
# The Hyperlane CLI, pinned by the lockfile that the rig uses.
CLI_LOCK = REPO / "scripts" / "rails" / "hyperlane"
HOME = Path(os.environ.get("PILOT_HOME") or Path.home() / "rails-pilot")
KEYS = HOME / "keys"

USDC = 10**6
DOLLAR = 10**9
ETHER = 10**18
GWEI = 10**9
ZERO = "0x" + "00" * 20
# What a transaction offers above the chain's gas price and above its estimate of gas,
# so that a block with a higher fee still takes it.
PRICE_MARGIN = (3, 2)
GAS_MARGIN = (5, 4)

# A public RPC of Base refuses the name that Python's HTTP client gives itself.
_opener = urllib.request.build_opener()
_opener.addheaders = [("User-Agent", "bittensor-rails-pilot")]
urllib.request.install_opener(_opener)


def say(text: str) -> None:
    print(f"[pilot] {text}", flush=True)


def die(text: str):
    sys.exit(f"[pilot] error: {text}")


# ---------------------------------------------------------------- settings


def merged(base: dict, over: dict) -> dict:
    """`base` with the values of `over`, table by table."""
    result = dict(base)
    for name, value in over.items():
        both = isinstance(value, dict) and isinstance(result.get(name), dict)
        result[name] = merged(result[name], value) if both else value
    return result


def settings() -> dict:
    """The settings of pilot.toml, with those of `local.toml` in the pilot's directory of
    state over them."""
    values = tomllib.loads((PILOT / "pilot.toml").read_text())
    local = HOME / "local.toml"
    return merged(values, tomllib.loads(local.read_text())) if local.exists() else values


def load(path: Path) -> dict:
    return json.loads(path.read_text())


def save(path: Path, value: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + "\n")


# ---------------------------------------------------------------- keys


def private_directory(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    os.chmod(path, 0o700)
    return path


def write_private(path: Path, text: str) -> None:
    """Writes a file that only its owner can read. It replaces what is there."""
    private_directory(path.parent)
    path.unlink(missing_ok=True)
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
        file.write(text)


def new_key(name: str) -> bool:
    """Makes the key of the account `name`, unless it exists. The key is made here, from
    the system's source of randomness, and it never leaves this machine."""
    path = KEYS / f"{name}.key"
    if path.exists():
        return False
    write_private(path, "0x" + secrets.token_hex(32) + "\n")
    return True


def read_key(path: Path) -> LocalAccount:
    """The account of a key file: one line, a private key in hex."""
    if not path.is_file():
        die(f"no key file at {path}")
    if path.stat().st_mode & 0o077:
        die(f"{path} is readable by other users of this machine: run `chmod 600 {path}`")
    try:
        return Account.from_key(path.read_text().strip())
    except ValueError:
        # The reason could quote the file's content: say nothing of it.
        die(f"{path} does not hold a private key in hex")


def account(name: str) -> LocalAccount:
    """The account `name` of the pilot's own keys."""
    return read_key(KEYS / f"{name}.key")


# ---------------------------------------------------------------- the hub


def wallet(keypair: Keypair) -> SimpleNamespace:
    """A keypair as the SDK takes a wallet."""
    public = Keypair(ss58_address=keypair.ss58_address)
    return SimpleNamespace(coldkey=keypair, coldkeypub=public, hotkey=keypair)


def keeper_wallet() -> SimpleNamespace:
    """The account that signs the keeper's calls of the hub: made from the keeper's key."""
    return wallet(Keypair.create_from_seed(bytes(account("keeper").key)))


def mirror(address: str) -> str:
    """The account on Bittensor that an EVM address acts as."""
    return h160_to_ss58(address)


def client(endpoint: str) -> bt.Client:
    return bt.Client(endpoint, fallback_endpoints=[], archive_endpoints=[])


# ---------------------------------------------------------------- an EVM chain


def selector(signature: str) -> bytes:
    return keccak(text=signature)[:4]


def calldata(signature: str, types: list[str], values: list) -> str:
    return "0x" + (selector(signature) + abi_encode(types, values)).hex()


@dataclass(frozen=True)
class Sent:
    """A transaction that a chain took: its gas, and the bytes of its data."""

    gas: int
    size: int
    value: int


class Rpc(EvmRpc):
    """An RPC endpoint that asks again when the network fails for a moment. A public
    endpoint does that often. A transaction is sent once: asking again could send it
    twice."""

    TRANSIENT = ("timed out", "request failed", "rate limit", "too many requests", "temporar")

    def call(self, method: str, params: list | None = None):
        for wait in (1, 2, 4, 8, 16, None):
            try:
                return super().call(method, params)
            except (ConnectionError, TimeoutError) as error:
                failure = error
            except EvmRpcError as error:
                if not any(sign in str(error).lower() for sign in self.TRANSIENT):
                    raise
                failure = error
            if wait is None or method == "eth_sendRawTransaction":
                raise failure
            time.sleep(wait)


class Chain:
    """One EVM chain."""

    def __init__(self, url: str):
        self.url = url
        self.rpc = Rpc(url, timeout=120.0)

    def read(self, to: str, signature: str, types: list[str], values: list, out: list[str]):
        result = self.rpc.eth_call({"to": to, "data": calldata(signature, types, values)})
        decoded = abi_decode(out, bytes.fromhex(result[2:]))
        return decoded[0] if len(decoded) == 1 else decoded

    def send(self, sender: LocalAccount, to: str, data: str = "0x", value: int = 0) -> dict:
        """Signs a transaction as `sender`, sends it and returns its receipt."""
        preview = prepare_transaction(self.rpc, sender.address, to, value_wei=value, data=data)
        preview.gas = preview.gas * GAS_MARGIN[0] // GAS_MARGIN[1]
        preview.gas_price_wei = preview.gas_price_wei * PRICE_MARGIN[0] // PRICE_MARGIN[1]
        result = send_transaction(self.rpc, sender, preview)
        if not result.get("success"):
            raise RuntimeError(f"the transaction of {sender.address} to {to} reverted: {result}")
        return self.rpc.call("eth_getTransactionReceipt", [result["tx_hash"]])

    def refusal(self, sender: str, to: str, data: str) -> bytes | None:
        """What the chain reverts a call of `to` by `sender` with, or `None` if it would
        carry the call out."""
        try:
            self.rpc.eth_call({"from": sender, "to": to, "data": data})
        except EvmRpcError as error:
            reason = error.data if isinstance(error.data, str) else ""
            return bytes.fromhex(reason[2:]) if reason.startswith("0x") else b""
        return None

    def balance(self, holder: str) -> int:
        return int(self.rpc.call("eth_getBalance", [holder, "latest"]), 16)

    def code(self, address: str) -> bytes:
        return bytes.fromhex(self.rpc.call("eth_getCode", [address, "latest"])[2:])

    def block(self) -> int:
        return int(self.rpc.call("eth_blockNumber", []), 16)

    def time(self) -> int:
        """The chain's clock: the time of its last block."""
        return int(self.rpc.call("eth_getBlockByNumber", ["latest", False])["timestamp"], 16)

    def owner(self, contract: str) -> str | None:
        """The owner of `contract`, or `None` if it has none."""
        try:
            return to_checksum_address(self.read(contract, "owner()", [], [], ["address"]))
        except Exception:  # no such function, or an answer that is no address
            return None

    def sent_by(self, sender: str, after: int) -> list[Sent]:
        """The transactions of `sender` in the blocks after block `after`."""
        found = []
        for number in range(after + 1, self.block() + 1):
            block = self.rpc.call("eth_getBlockByNumber", [hex(number), True])
            for transaction in block["transactions"]:
                if transaction["from"].lower() != sender.lower():
                    continue
                receipt = self.rpc.call("eth_getTransactionReceipt", [transaction["hash"]])
                found.append(
                    Sent(
                        int(receipt["gasUsed"], 16),
                        len(transaction["input"]) // 2 - 1,
                        int(transaction["value"], 16),
                    )
                )
        return found


def open_spoke(base: dict, url: str) -> Spoke:
    """The rails' contracts on Base, read through an endpoint that asks again."""
    spoke = Spoke(base, url)
    spoke.rpc = Rpc(url, timeout=60.0)
    return spoke


def hand_over(chain: Chain, sender: LocalAccount, contracts: dict, owner: str) -> list[str]:
    """Gives `owner` every contract of `contracts` that `sender` owns. Returns the names
    of those contracts."""
    moved = []
    for name, address in contracts.items():
        if chain.owner(address) != sender.address:
            continue
        chain.send(sender, address, calldata("transferOwnership(address)", ["address"], [owner]))
        if chain.owner(address) != to_checksum_address(owner):
            die(f"{name} at {address} did not take {owner} as its owner")
        moved.append(name)
    return moved


# ---------------------------------------------------------------- the transport


def hyperlane_cli() -> str:
    """The Hyperlane CLI, installed from the lockfile next to the rig's configuration.
    The lockfile names the one package by its hash, and no install script runs."""
    directory = HOME / "hyperlane-cli"
    binary = directory / "node_modules" / ".bin" / "hyperlane"
    lock = directory / "package-lock.json"
    wanted = (CLI_LOCK / "package-lock.json").read_text()
    if binary.exists() and lock.exists() and lock.read_text() == wanted:
        return str(binary)
    say("installing the Hyperlane CLI from its lockfile")
    directory.mkdir(parents=True, exist_ok=True)
    for name in ("package.json", "package-lock.json"):
        (directory / name).write_text((CLI_LOCK / name).read_text())
    command = [
        "npm",
        "ci",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
        "--prefix",
        str(directory),
    ]
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        die(f"the Hyperlane CLI did not install:\n{result.stdout[-2000:]}\n{result.stderr[-2000:]}")
    return str(binary)


def chain_metadata(network: dict, url: str, reorg_period, stack: str) -> dict:
    """A chain as the transport's tools know it."""
    coin = network.get("coin_name", ("Ether", "ETH"))
    return {
        "name": network["name"],
        "protocol": "ethereum",
        "chainId": network["chain_id"],
        "domainId": network["domain"],
        "displayName": f"{network['title']} (unofficial rails test)",
        "nativeToken": {"name": coin[0], "symbol": coin[1], "decimals": 18},
        "rpcUrls": [{"http": url}],
        "blocks": {
            "confirmations": 1,
            "reorgPeriod": reorg_period,
            "estimateBlockTime": network["block_time"],
        },
        "technicalStack": stack,
    }


def deploy_transport(
    chain: Chain,
    metadata: dict,
    deployer: LocalAccount,
    signers: list[str],
    threshold: int,
    fee: dict,
) -> dict:
    """Deploys the transport's core contracts with a Mailbox of the pilot's own.

    The security module is the multisig of the bridge signers. The Mailbox's default hook
    is its merkle tree hook, so a message costs no interchain gas, and its required hook
    charges the protocol fee. Returns the contracts' addresses, the block before the
    first of them, and the deployer as the owner of all: the caller hands them on.
    """
    name = metadata["name"]
    registry = HOME / "registry"
    directory = registry / "chains" / name
    directory.mkdir(parents=True, exist_ok=True)
    # JSON is YAML: the tools read it as either.
    (directory / "metadata.yaml").write_text(json.dumps(metadata, indent=2) + "\n")
    (directory / "addresses.yaml").unlink(missing_ok=True)
    config = HOME / "registry" / f"{name}.core-config.json"
    config.write_text(
        json.dumps(
            {
                "owner": deployer.address,
                "defaultIsm": {
                    "type": "messageIdMultisigIsm",
                    "validators": signers,
                    "threshold": threshold,
                },
                "defaultHook": {"type": "merkleTreeHook"},
                "requiredHook": {
                    "type": "protocolFee",
                    "owner": deployer.address,
                    "beneficiary": fee["beneficiary"],
                    "maxProtocolFee": str(fee["ceiling"]),
                    "protocolFee": str(fee["fee"]),
                },
            },
            indent=2,
        )
        + "\n"
    )
    start = chain.block()
    command = [
        hyperlane_cli(), "core", "deploy", "--registry", str(registry), "--overrides", " ",
        "--chain", name, "--config", str(config), "--yes",
    ]  # fmt: skip
    # The key reaches the tool in its environment: it is in no command line and no log.
    environment = {**os.environ, "HYP_KEY": deployer.key.hex()}
    result = subprocess.run(command, env=environment, capture_output=True, text=True, check=False)
    log = HOME / "logs" / f"transport-{name}.log"
    log.parent.mkdir(parents=True, exist_ok=True)
    log.write_text(result.stdout + "\n" + result.stderr)
    if result.returncode != 0 or not (directory / "addresses.yaml").exists():
        die(f"the transport did not deploy on {name}: see {log}")
    addresses = yaml.safe_load((directory / "addresses.yaml").read_text())
    mailbox = addresses["mailbox"]
    addresses["ism"] = to_checksum_address(chain.read(mailbox, "defaultIsm()", [], [], ["address"]))
    addresses["requiredHook"] = to_checksum_address(
        chain.read(mailbox, "requiredHook()", [], [], ["address"])
    )
    check_transport(chain, metadata, addresses, signers, threshold)
    return {"contracts": addresses, "from": start}


def check_transport(
    chain: Chain, metadata: dict, addresses: dict, signers: list[str], threshold: int
) -> None:
    """Checks on the chain that the transport is what the pilot asked for."""
    mailbox = addresses["mailbox"]
    domain = chain.read(mailbox, "localDomain()", [], [], ["uint32"])
    if domain != metadata["domainId"]:
        die(f"the Mailbox has the domain {domain}, not {metadata['domainId']}")
    hook = chain.read(mailbox, "defaultHook()", [], [], ["address"])
    if hook.lower() != addresses["merkleTreeHook"].lower():
        die("the Mailbox's default hook is not its merkle tree hook")
    validators, needed = chain.read(
        addresses["ism"], "validatorsAndThreshold(bytes)", ["bytes"], [b""], ["address[]", "uint8"]
    )
    if sorted(v.lower() for v in validators) != sorted(s.lower() for s in signers):
        die(f"the security module names other signers: {validators}")
    if needed != threshold:
        die(f"the security module asks for {needed} signatures, not {threshold}")


# ---------------------------------------------------------------- Foundry


def forge_script(
    script: str, chain: Chain, sender: LocalAccount, variables: dict, output: str, *, legacy: bool
) -> dict:
    """Runs a script of contracts/evm as `sender`, and returns the addresses that it
    wrote. The key reaches forge in a keystore file that exists for this call only."""
    name = script.split(":")[0].rsplit("/", 1)[1]
    with tempfile.TemporaryDirectory() as directory:
        os.chmod(directory, 0o700)
        password = secrets.token_hex(16)
        keystore = Path(directory) / "sender.json"
        write_private(keystore, json.dumps(sender.encrypt(password)))
        password_file = Path(directory) / "password"
        write_private(password_file, password)
        command = [
            "forge", "script", script, "--rpc-url", chain.url, "--keystore", str(keystore),
            "--password-file", str(password_file), "--broadcast", "--slow",
        ]  # fmt: skip
        if legacy:
            # Bittensor's EVM prices gas the old way.
            command.append("--legacy")
        environment = {**os.environ, **{key: str(value) for key, value in variables.items()}}
        environment["OUTPUT"] = output
        result = subprocess.run(
            command, cwd=CONTRACTS, env=environment, capture_output=True, text=True, check=False
        )
    if result.returncode != 0:
        die(f"{name} failed:\n{result.stdout[-3000:]}\n{result.stderr[-3000:]}")
    return load(CONTRACTS / "deployments" / output)


def install_contracts() -> None:
    """Fetches what the contracts are built from, at the versions that foundry.toml pins."""
    (CONTRACTS / "deployments").mkdir(exist_ok=True)
    if (CONTRACTS / "dependencies").is_dir():
        return
    say("fetching the contracts' dependencies")
    result = subprocess.run(
        ["forge", "soldeer", "install"], cwd=CONTRACTS, capture_output=True, text=True, check=False
    )
    if result.returncode != 0:
        die(f"the contracts' dependencies did not install:\n{result.stderr[-2000:]}")


def need(*tools: str) -> None:
    missing = [tool for tool in tools if shutil.which(tool) is None]
    if missing:
        die(f"not installed, or not on PATH: {', '.join(missing)}")
