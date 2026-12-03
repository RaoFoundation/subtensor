// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {TimelockController} from "@openzeppelin/contracts/governance/TimelockController.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";
import {Script} from "forge-std/Script.sol";

import {Portal} from "../src/Portal.sol";
import {Vault} from "../src/Vault.sol";
import {IMailbox} from "../src/interfaces/IMailbox.sol";
import {IPortal} from "../src/interfaces/IPortal.sol";
import {MockStable} from "../src/mocks/MockStable.sol";

/// @notice Deploys a spoke: the timelock that owns it, the vault and the portal.
///
/// Environment:
/// - `MAILBOX`: the transport's Mailbox on this chain.
/// - `HUB_DOMAIN`: the transport domain of Bittensor.
/// - `GATEWAY`: the gateway contract on Bittensor's EVM.
/// - `MULTISIG`: proposes and executes through the timelock.
/// - `GUARDIAN`: may pause.
/// - `STABLE`: the stablecoin. Leave unset only on a local network: a mock is deployed.
/// - `TIMELOCK_DELAY`: seconds. Defaults to 48 hours.
/// - `RELEASE_LIMIT`, `RELEASE_PERIOD`: the vault's allowance, in the stablecoin's units
///   and in seconds.
/// - `CEILING_ESCROW`, `CEILING_MESSAGE`, `CEILING_CHAIN_HOURLY`, `CEILING_NETUID_HOURLY`,
///   `CEILING_BASKET_HOURLY`: the portal's hard ceiling, in whole dollars: the most that
///   it lets the hub's limits be. They have no default: decide them. The hub's limits
///   start at 50,000 dollars in escrow, 2,000 a message, 5,000 an hour for the chain and
///   2,000 an hour for a subnet and for a basket;
///   a ceiling at those values means that every raise also waits for this chain's
///   timelock.
/// - `ISM`: the security module that verifies the hub's messages: the rails' own multisig
///   module of the bridge signers. Leave unset only on a local network: the transport's
///   default is used.
/// - `HOOK`: the transport's hook for the portal's orders. Defaults to the transport's
///   default hook. On a network where that hook charges for gas, name the Mailbox's
///   merkle tree hook: the protocol's relayers carry the rails' messages without a
///   payment on this chain.
/// - `NAME_PREFIX`, `SYMBOL_PREFIX`: the deployment's label: what the portal puts before
///   the name and before the symbol of every token that it creates. Leave both unset at
///   the canonical deployment. Any other deployment on a public network names itself:
///   a test sets "TEST unofficial" and "TEST-". A space follows the name's prefix.
/// - `OUTPUT`: where to write the addresses, under `deployments/`.
contract DeploySpoke is Script {
    function run() external {
        vm.startBroadcast();
        (, address deployer,) = vm.readCallers();
        address stable = vm.envOr("STABLE", address(0));
        if (stable == address(0)) {
            require(block.chainid != 8453 && block.chainid != 1, "set STABLE on a public network");
            stable = address(new MockStable());
        }
        TimelockController timelock = _timelock();
        Portal implementation = new Portal();
        // The vault is built for the portal's address: the contract after the vault.
        address proxy = vm.computeCreateAddress(deployer, vm.getNonce(deployer) + 1);
        Vault vault = new Vault(
            IERC20(stable),
            IPortal(proxy),
            address(timelock),
            vm.envAddress("GUARDIAN"),
            uint128(vm.envUint("RELEASE_LIMIT")),
            uint64(vm.envUint("RELEASE_PERIOD"))
        );
        Portal portal = _portal(implementation, timelock, vault);
        require(address(portal) == proxy, "the portal is not where the vault expects it");
        vm.stopBroadcast();

        string memory json = "spoke";
        vm.serializeAddress(json, "timelock", address(timelock));
        vm.serializeAddress(json, "stable", stable);
        vm.serializeAddress(json, "vault", address(vault));
        vm.serializeAddress(json, "portal", address(portal));
        vm.serializeAddress(json, "portalImplementation", address(implementation));
        string memory output = vm.serializeAddress(json, "tao", address(portal.tao()));
        vm.writeJson(output, string.concat("deployments/", vm.envString("OUTPUT")));
    }

    function _timelock() private returns (TimelockController) {
        address[] memory holders = new address[](1);
        holders[0] = vm.envAddress("MULTISIG");
        return new TimelockController(
            vm.envOr("TIMELOCK_DELAY", uint256(48 hours)), holders, holders, address(0)
        );
    }

    function _portal(Portal implementation, TimelockController timelock, Vault vault)
        private
        returns (Portal)
    {
        address ism = vm.envOr("ISM", address(0));
        require(
            ism != address(0) || (block.chainid != 8453 && block.chainid != 1),
            "set ISM on a public network"
        );
        bytes memory initialize = abi.encodeCall(
            Portal.initialize,
            (
                address(timelock),
                vm.envAddress("GUARDIAN"),
                IMailbox(vm.envAddress("MAILBOX")),
                ism,
                vm.envOr("HOOK", address(0)),
                uint32(vm.envUint("HUB_DOMAIN")),
                bytes32(uint256(uint160(vm.envAddress("GATEWAY")))),
                vault,
                _ceiling(),
                _label()
            )
        );
        return Portal(payable(address(new ERC1967Proxy(address(implementation), initialize))));
    }

    /// @dev Foundry drops the spaces at the ends of a variable, so the space between the
    /// name's prefix and a token's name is put here.
    function _label() private view returns (Portal.Label memory) {
        string memory name = vm.envOr("NAME_PREFIX", string(""));
        return Portal.Label({
            name: bytes(name).length == 0 ? name : string.concat(name, " "),
            symbol: vm.envOr("SYMBOL_PREFIX", string(""))
        });
    }

    /// @dev The ceiling is given in whole dollars; the portal counts with 9 decimals.
    function _ceiling() private view returns (Portal.Ceiling memory) {
        return Portal.Ceiling({
            escrowCap: _dollars("CEILING_ESCROW"),
            perMessage: _dollars("CEILING_MESSAGE"),
            chainHourly: _dollars("CEILING_CHAIN_HOURLY"),
            netuidHourly: _dollars("CEILING_NETUID_HOURLY"),
            basketHourly: _dollars("CEILING_BASKET_HOURLY")
        });
    }

    function _dollars(string memory name) private view returns (uint64) {
        return SafeCast.toUint64(vm.envUint(name) * 1e9);
    }
}
