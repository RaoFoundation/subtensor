"""Deploys the pilot's side of Base: a transport of its own, the admin multisig, the
timelock, the vault and the portal.

    pilot.sh base --key-file KEY --box BOX.json              # checks, and sends nothing
    pilot.sh base --key-file KEY --box BOX.json --fork       # a fork here, and the cost
    pilot.sh base --key-file KEY --box BOX.json --broadcast  # sends to Base

`KEY` is a file with the private key of the deployer, in hex: an account that holds coin
on Base. `BOX.json` comes from the machine that runs the pilot's services
(`pilot.sh hub`): the addresses of the bridge signers, the relayer, the guardian and the
owners, and the gateway on the hub. This script holds none of their keys.

What it does, in order:

1. checks the chain against pilot.toml: USDC, Safe's contracts, the deployment proxy;
2. creates the admin multisig: a Safe of the owners;
3. deploys the transport with the Hyperlane CLI: a Mailbox of the pilot's own, whose
   security module is the multisig of the bridge signers. Nothing of the pilot touches
   Hyperlane's own deployment on Base;
4. deploys the timelock, the vault and the portal with `DeploySpoke.s.sol`. The portal
   takes the pilot's label, so that every token that it creates says that it is a test;
5. gives the transport's contracts to the timelock;
6. gives the portal the coin for the transport's charge, and the relayer, the signers
   and the guardian the coin for their gas;
7. checks on the chain what it deployed, and writes the addresses to `base.json` in the
   pilot's directory of state.

A run that stopped half way goes on where it stopped: the script keeps what each step
deployed in `base.state.json`. `--fresh` starts again from nothing.

It needs `forge` and `anvil` (Foundry), Node.js 22 or newer with `npm`, and the SDK's
Python environment (`sdk/python`): `pilot.sh` runs it there.
"""

from __future__ import annotations

import argparse
import secrets
import subprocess
import time
from pathlib import Path

from common import (
    DOLLAR,
    ETHER,
    GWEI,
    HOME,
    PRICE_MARGIN,
    USDC,
    ZERO,
    Chain,
    Rpc,
    Sent,
    calldata,
    chain_metadata,
    deploy_transport,
    die,
    forge_script,
    hand_over,
    install_contracts,
    load,
    need,
    read_key,
    save,
    say,
    selector,
    settings,
)
from eth_abi import encode as abi_encode
from eth_account.signers.local import LocalAccount
from eth_utils import keccak, to_checksum_address

FORK_PORT = 8547
PROXY_CREATION = keccak(text="ProxyCreation(address,address)")
# The roles of OpenZeppelin's TimelockController.
PROPOSER = keccak(text="PROPOSER_ROLE")
EXECUTOR = keccak(text="EXECUTOR_ROLE")


def verify(chain: Chain, base: dict) -> None:
    """Checks the chain against pilot.toml. Sends nothing."""
    found = chain.rpc.chain_id()
    if found != base["chain_id"]:
        die(f"the chain at {chain.url} is {found}, not {base['title']} ({base['chain_id']})")
    trusted = {
        "USDC": base["stable"],
        "the Safe's factory": base["safe_proxy_factory"],
        "the Safe's code": base["safe_singleton"],
        "the Safe's fallback handler": base["safe_fallback_handler"],
        "the deployment proxy": base["create2_deployer"],
        "the fee oracle": base["l1_fee_oracle"],
    }
    for what, address in trusted.items():
        if not chain.code(address):
            die(f"{what}, {address}, has no code on {base['title']}")
    symbol = chain.read(base["stable"], "symbol()", [], [], ["string"])
    decimals = chain.read(base["stable"], "decimals()", [], [], ["uint8"])
    if (symbol, decimals) != ("USDC", 6):
        die(f"the stablecoin is {symbol} with {decimals} decimals, not USDC")
    say(f"{base['title']} (chain {found}) is as pilot.toml says. USDC is {base['stable']}")


def describe(chain: Chain, cfg: dict, box: dict, deployer: LocalAccount) -> None:
    """Says what the deployment would be. Sends nothing."""
    base, pilot = cfg["base"], cfg["pilot"]
    ceiling, release = base["ceiling"], base["release"]
    say(
        f"the portal's ceiling: {ceiling['escrow']:,} dollars in escrow, {ceiling['message']:,} "
        f"a message, {ceiling['chain_hourly']:,} an hour for the chain, "
        f"{ceiling['netuid_hourly']:,} for a subnet, {ceiling['basket_hourly']:,} for a basket. "
        f"The vault releases {release['limit']:,} USDC in {release['period']:,} seconds. The "
        f"timelock waits {base['timelock_delay'] / 3_600:g} hours"
    )
    say(
        f'every token has "{pilot["label_name"]}" and a space before its name, and '
        f'"{pilot["label_symbol"]}" before its symbol'
    )
    accounts = box["accounts"]
    say(
        f"{pilot['threshold']} of these {len(accounts['signers'])} bridge signers pass a "
        f"message: {', '.join(accounts['signers'])}"
    )
    say(
        f"{pilot['owner_threshold']} of these {len(accounts['owners'])} owners are the admin: "
        f"{', '.join(accounts['owners'])}. The guardian is {accounts['guardian']}, and the "
        f"relayer is {accounts['relayer']}"
    )
    say(
        f"the hub's gateway is {box['hub']['gateway']}, and the hub's domain is "
        f"{box['hub']['domain']}"
    )
    say(
        f"the deployer {deployer.address} holds {chain.balance(deployer.address) / ETHER:.6f} "
        f"ETH and has sent {chain.rpc.get_nonce(deployer.address)} transactions. It needs "
        f"{base['coin']['needed'] / ETHER:g} ETH"
    )


# ---------------------------------------------------------------- the deployment


def create_safe(chain: Chain, base: dict, deployer: LocalAccount, owners: list[str], needed: int):
    """A Safe of `owners` that acts with the signatures of `needed`. Returns its address."""
    setup = selector("setup(address[],uint256,address,bytes,address,address,uint256,address)")
    setup += abi_encode(
        ["address[]", "uint256", "address", "bytes", "address", "address", "uint256", "address"],
        [owners, needed, ZERO, b"", base["safe_fallback_handler"], ZERO, 0, ZERO],
    )
    receipt = chain.send(
        deployer,
        base["safe_proxy_factory"],
        calldata(
            "createProxyWithNonce(address,bytes,uint256)",
            ["address", "bytes", "uint256"],
            [base["safe_singleton"], setup, secrets.randbits(64)],
        ),
    )
    for log in receipt["logs"]:
        if bytes.fromhex(log["topics"][0][2:]) == PROXY_CREATION:
            return to_checksum_address("0x" + log["topics"][1][-40:])
    die("the Safe's factory created no Safe")


def deploy(chain: Chain, cfg: dict, box: dict, deployer: LocalAccount, state: dict, keep) -> dict:
    """The whole deployment. `state` holds what an earlier run deployed, and `keep` saves
    it after each step. Returns the addresses."""
    base, pilot, accounts = cfg["base"], cfg["pilot"], box["accounts"]

    if "safe" not in state:
        state["safe"] = create_safe(
            chain, base, deployer, accounts["owners"], pilot["owner_threshold"]
        )
        keep()
    safe = state["safe"]
    say(f"the admin multisig, a Safe of {len(accounts['owners'])} owners: {safe}")

    if "transport" not in state:
        say("deploying the transport: this takes some minutes")
        state["transport"] = deploy_transport(
            chain,
            chain_metadata(base, chain.url, base["reorg_period"], "opstack"),
            deployer,
            accounts["signers"],
            pilot["threshold"],
            {
                "fee": pilot["transport_fee"],
                "ceiling": pilot["transport_fee_ceiling"],
                "beneficiary": safe,
            },
        )
        keep()
    transport = state["transport"]["contracts"]
    say(f"the transport's Mailbox: {transport['mailbox']}. Its security module: {transport['ism']}")

    if "spoke" not in state:
        ceiling = base["ceiling"]
        state["spoke"] = forge_script(
            "script/DeploySpoke.s.sol:DeploySpoke",
            chain,
            deployer,
            {
                "MAILBOX": transport["mailbox"],
                "HUB_DOMAIN": box["hub"]["domain"],
                "GATEWAY": to_checksum_address(box["hub"]["gateway"]),
                "MULTISIG": safe,
                "GUARDIAN": accounts["guardian"],
                "STABLE": base["stable"],
                "TIMELOCK_DELAY": base["timelock_delay"],
                "RELEASE_LIMIT": base["release"]["limit"] * USDC,
                "RELEASE_PERIOD": base["release"]["period"],
                "CEILING_ESCROW": ceiling["escrow"],
                "CEILING_MESSAGE": ceiling["message"],
                "CEILING_CHAIN_HOURLY": ceiling["chain_hourly"],
                "CEILING_NETUID_HOURLY": ceiling["netuid_hourly"],
                "CEILING_BASKET_HOURLY": ceiling["basket_hourly"],
                "ISM": transport["ism"],
                # The merkle tree hook: an order costs no interchain gas.
                "HOOK": transport["merkleTreeHook"],
                "NAME_PREFIX": pilot["label_name"],
                "SYMBOL_PREFIX": pilot["label_symbol"],
            },
            "pilot-base.json",
            legacy=False,
        )
        keep()
    spoke = state["spoke"]
    say(f"the portal: {spoke['portal']}. The vault: {spoke['vault']}")

    # An upgrade of the Mailbox could deliver any message to the portal. So what the
    # deployer owns of the transport goes to the timelock, as the portal did.
    moved = hand_over(chain, deployer, transport, spoke["timelock"])
    if moved:
        say(f"the timelock {spoke['timelock']} now owns the transport's {', '.join(moved)}")

    # The portal pays the transport's charge for each order. The relayer delivers, each
    # signer announces once where its signatures are, and the guardian pauses. The
    # owners send nothing: they sign, and anyone sends for the Safe.
    coin = base["coin"]
    gifts = [(spoke["portal"], coin["portal"]), (accounts["relayer"], coin["relayer"])]
    gifts += [(signer, coin["signer"]) for signer in accounts["signers"]]
    gifts.append((accounts["guardian"], coin["guardian"]))
    for address, amount in gifts:
        if chain.balance(address) < amount:
            chain.send(deployer, address, value=amount)

    return {
        "chainId": base["chain_id"],
        "domain": base["domain"],
        "from": state["transport"]["from"],
        "label": {"name": pilot["label_name"] + " ", "symbol": pilot["label_symbol"]},
        "transport": transport,
        "safe": safe,
        **spoke,
    }


def check(chain: Chain, cfg: dict, box: dict, deployed: dict) -> None:
    """Reads back from the chain what the pilot depends on, and stops if any of it is not
    what pilot.toml says."""
    base, pilot, accounts = cfg["base"], cfg["pilot"], box["accounts"]
    portal, timelock, transport = deployed["portal"], deployed["timelock"], deployed["transport"]

    def expect(what: str, found, wanted) -> None:
        lower = lambda value: value.lower() if isinstance(value, str) else value  # noqa: E731
        if lower(found) != lower(wanted):
            die(f"{what} is {found}, not {wanted}")

    def read(to: str, signature: str, out: str, types=(), values=()):
        return chain.read(to, signature, list(types), list(values), [out])

    expect("the portal's owner", read(portal, "owner()", "address"), timelock)
    expect("the portal's guardian", read(portal, "guardian()", "address"), accounts["guardian"])
    expect("the portal's Mailbox", read(portal, "mailbox()", "address"), transport["mailbox"])
    expect(
        "the portal's security module",
        read(portal, "interchainSecurityModule()", "address"),
        transport["ism"],
    )
    expect("the portal's hook", read(portal, "hook()", "address"), transport["merkleTreeHook"])
    expect("the hub's domain", read(portal, "hubDomain()", "uint32"), box["hub"]["domain"])
    gateway = "0x" + read(portal, "gateway()", "bytes32").hex()[-40:]
    expect("the hub's gateway", gateway, box["hub"]["gateway"])
    expect("the vault's stablecoin", read(deployed["vault"], "stable()", "address"), base["stable"])
    expect("the vault's portal", read(deployed["vault"], "portal()", "address"), portal)
    expect(
        "the timelock's delay", read(timelock, "getMinDelay()", "uint256"), base["timelock_delay"]
    )
    for name, role in (("proposer", PROPOSER), ("executor", EXECUTOR)):
        held = chain.read(
            timelock,
            "hasRole(bytes32,address)",
            ["bytes32", "address"],
            [role, deployed["safe"]],
            ["bool"],
        )
        expect(f"whether the Safe is the timelock's {name}", held, True)
    owners = read(deployed["safe"], "getOwners()", "address[]")
    expect(
        "the Safe's owners",
        sorted(o.lower() for o in owners),
        sorted(o.lower() for o in accounts["owners"]),
    )
    expect(
        "the Safe's threshold",
        read(deployed["safe"], "getThreshold()", "uint256"),
        pilot["owner_threshold"],
    )

    # The ceiling is what pilot.toml says, in dollars with 9 decimals, and no limit that
    # the portal applies is above it, whatever the hub sent.
    ceiling = base["ceiling"]
    names = ("escrow", "message", "chain_hourly", "netuid_hourly", "basket_hourly")
    held = chain.read(portal, "ceiling()", [], [], ["uint64"] * 5)
    expect("the portal's ceiling", list(held), [ceiling[name] * DOLLAR for name in names])
    escrow, message, chain_hourly, netuid_hourly, _, basket_hourly = chain.read(
        portal, "limits()", [], [], ["uint64"] * 6
    )
    applied = (escrow, message, chain_hourly, netuid_hourly, basket_hourly)
    if any(limit > top for limit, top in zip(applied, held)):
        die(f"the portal applies limits above its ceiling: {applied}")

    # The label, on the token that exists already.
    label = chain.read(portal, "label()", [], [], ["string", "string"])
    expect("the portal's label", list(label), [pilot["label_name"] + " ", pilot["label_symbol"]])
    expect(
        "the name of canonical TAO",
        read(deployed["tao"], "name()", "string"),
        pilot["label_name"] + " Bittensor",
    )
    expect(
        "the symbol of canonical TAO",
        read(deployed["tao"], "symbol()", "string"),
        pilot["label_symbol"] + "TAO",
    )

    for name in ("mailbox", "proxyAdmin", "requiredHook"):
        expect(f"the owner of the transport's {name}", chain.owner(transport[name]), timelock)
    say("the owners, the limits, the label and the transport are as pilot.toml says")


# ---------------------------------------------------------------- the cost


def report_cost(live: Rpc, base: dict, sent: list[Sent]) -> None:
    """Says what the deployer's transactions cost at the fees that Base has now: their
    gas at the price that the script offers, and the most that their data can cost on
    Ethereum."""
    price = live.gas_price()
    offered = price * PRICE_MARGIN[0] // PRICE_MARGIN[1]
    gas = sum(entry.gas for entry in sent)
    data_fee = 0
    for entry in sent:
        # The bytes of a transaction around its data: about a hundred.
        question = calldata("getL1FeeUpperBound(uint256)", ["uint256"], [entry.size + 120])
        data_fee += int(live.eth_call({"to": base["l1_fee_oracle"], "data": question}), 16)
    fees = gas * offered + data_fee
    given = sum(entry.value for entry in sent)
    say(
        f"the deployer's {len(sent)} transactions use {gas:,} gas. Base's gas price is "
        f"{price / GWEI:.4f} gwei now, and the script offers {PRICE_MARGIN[0] / PRICE_MARGIN[1]:g} "
        f"times that: {fees / ETHER:.6f} ETH for gas and for the data on Ethereum"
    )
    say(
        f"it gives out {given / ETHER:.6f} ETH of coin. In all {(fees + given) / ETHER:.6f} ETH "
        f"now, and {(10 * fees + given) / ETHER:.6f} ETH with fees ten times higher. "
        f"pilot.toml asks the deployer for {base['coin']['needed'] / ETHER:g} ETH"
    )


# ---------------------------------------------------------------- the runs


def start_fork(url: str, chain_id: int) -> subprocess.Popen:
    return subprocess.Popen(
        ["anvil", "--fork-url", url, "--port", str(FORK_PORT), "--chain-id", str(chain_id),
         "--retries", "8", "--timeout", "60000", "--silent"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )  # fmt: skip


def on_a_fork(cfg: dict, box: dict, deployer: LocalAccount, live: str) -> None:
    """Deploys to a fork of Base on this machine, checks it, and says what it costs."""
    anvil = start_fork(live, cfg["base"]["chain_id"])
    try:
        chain = Chain(f"http://127.0.0.1:{FORK_PORT}")
        for _ in range(60):
            try:
                chain.rpc.chain_id()
                break
            except ConnectionError:  # the fork is still starting
                time.sleep(1)
        else:
            die(f"no fork of {live} started")
        chain.rpc.call("anvil_setBalance", [deployer.address, hex(ETHER)])
        start = chain.block()
        deployed = deploy(chain, cfg, box, deployer, {}, lambda: None)
        check(chain, cfg, box, deployed)
        save(HOME / "base.fork.json", deployed)
        report_cost(Rpc(live, timeout=120.0), cfg["base"], chain.sent_by(deployer.address, start))
        say("the fork is gone, and nothing was sent to Base. Send with --broadcast")
    finally:
        anvil.terminate()


def on_base(cfg: dict, box: dict, deployer: LocalAccount, live: str, fresh: bool) -> None:
    """Deploys to Base."""
    base, chain = cfg["base"], Chain(live)
    held = chain.balance(deployer.address)
    if held < base["coin"]["needed"]:
        die(
            f"the deployer {deployer.address} needs {base['coin']['needed'] / ETHER:g} ETH on "
            f"{base['title']}, and holds {held / ETHER:.6f}"
        )
    progress = HOME / "base.state.json"
    state = {} if fresh or not progress.exists() else load(progress)
    if state:
        say(f"going on from {progress}: {', '.join(state)} are deployed")
    deployed = deploy(chain, cfg, box, deployer, state, lambda: save(progress, state))
    check(chain, cfg, box, deployed)
    save(HOME / "base.json", deployed)
    spent = (held - chain.balance(deployer.address)) / ETHER
    say(f"the deployer spent {spent:.6f} ETH: gas, and the coin that it gave out")
    say(f"wrote {HOME / 'base.json'}: copy it to the machine that runs the pilot's services")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--key-file", type=Path, required=True, help="The deployer's key.")
    parser.add_argument(
        "--box", type=Path, required=True, help="The addresses from the services' machine."
    )
    parser.add_argument("--fork", action="store_true", help="Deploy to a fork on this machine.")
    parser.add_argument("--broadcast", action="store_true", help="Send the transactions to Base.")
    parser.add_argument("--fresh", action="store_true", help="Forget what an earlier run deployed.")
    parser.add_argument("--rpc-url", help="An RPC of Base. Default: the first of pilot.toml.")
    arguments = parser.parse_args()
    if arguments.fork and arguments.broadcast:
        parser.error("--fork and --broadcast do not go together")

    cfg = settings()
    base = cfg["base"]
    if base["chain_id"] == 8453 and base["timelock_delay"] < 48 * 3_600:
        die("Base has real funds: its timelock waits 48 hours or more")
    box = load(arguments.box)
    if not box.get("hub", {}).get("gateway"):
        die(f"{arguments.box} names no gateway: run `pilot.sh hub` on the services' machine first")
    if len(box["accounts"]["signers"]) != cfg["pilot"]["signers"]:
        die(f"{arguments.box} does not name {cfg['pilot']['signers']} bridge signers")
    deployer = read_key(arguments.key_file)
    live = arguments.rpc_url or base["rpc"][0]

    chain = Chain(live)
    verify(chain, base)
    describe(chain, cfg, box, deployer)
    if not (arguments.fork or arguments.broadcast):
        say("nothing was sent. Rehearse with --fork. Send with --broadcast")
        return
    need("forge", "anvil", "npm")
    install_contracts()
    if arguments.fork:
        on_a_fork(cfg, box, deployer, live)
    else:
        on_base(cfg, box, deployer, live, arguments.fresh)


if __name__ == "__main__":
    main()
