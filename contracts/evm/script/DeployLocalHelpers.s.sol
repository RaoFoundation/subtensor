// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Script} from "forge-std/Script.sol";

import {MockMulticall3} from "../src/mocks/MockMulticall3.sol";
import {MockWalletFactory} from "../src/mocks/MockWallet.sol";

/// @notice Deploys what only a local rig needs for its end-to-end test of contract
/// wallets: a factory of test wallets, and the multicall that a public network already
/// has.
///
/// Environment:
/// - `OUTPUT`: where to write the addresses, under `deployments/`.
contract DeployLocalHelpers is Script {
    function run() external {
        require(block.chainid != 8453 && block.chainid != 1, "local networks only");
        vm.startBroadcast();
        MockWalletFactory factory = new MockWalletFactory();
        MockMulticall3 multicall = new MockMulticall3();
        vm.stopBroadcast();

        string memory json = "helpers";
        vm.serializeAddress(json, "walletFactory", address(factory));
        string memory output = vm.serializeAddress(json, "multicall3", address(multicall));
        vm.writeJson(output, string.concat("deployments/", vm.envString("OUTPUT")));
    }
}
