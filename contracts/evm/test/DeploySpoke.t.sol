// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {TimelockController} from "@openzeppelin/contracts/governance/TimelockController.sol";
import {Test} from "forge-std/Test.sol";

import {DeploySpoke} from "../script/DeploySpoke.s.sol";
import {Portal} from "../src/Portal.sol";

/// Answers `getMinDelay` with two days and nothing else: not a timelock.
contract DelayOnly {
    function getMinDelay() external pure returns (uint256) {
        return 2 days;
    }
}

/// Answers every call with the word 2 days, whatever is asked.
contract AnswersAnything {
    fallback(bytes calldata) external returns (bytes memory) {
        return abi.encode(uint256(2 days));
    }
}

contract DeploySpokeTest is Test {
    uint256 internal constant KEY = 0xA11CE;
    string internal constant OUTPUT = "deploy-spoke-test.json";

    DeploySpoke internal script;
    address internal deployer;

    function setUp() public {
        script = new DeploySpoke();
        deployer = vm.addr(KEY);
        vm.setEnv("PRIVATE_KEY", vm.toString(bytes32(KEY)));
        vm.setEnv("MAILBOX", vm.toString(makeAddr("mailbox")));
        vm.setEnv("HUB_DOMAIN", "964");
        vm.setEnv("HUB", vm.toString(bytes32(uint256(0x4855))));
        vm.setEnv("HOOK", vm.toString(bytes32(uint256(0x4800))));
        vm.setEnv("VALIDATORS", vm.toString(makeAddr("validator")));
        vm.setEnv("THRESHOLD", "1");
        vm.setEnv("EPOCH", "0");
        vm.setEnv("OWNER", vm.toString(makeAddr("owner")));
        vm.setEnv("GUARDIAN", vm.toString(makeAddr("guardian")));
        vm.setEnv("RELEASE_LIMIT", "1000");
        vm.setEnv("RELEASE_PERIOD", "86400");
        vm.setEnv("CEILING_ESCROW", "50000");
        vm.setEnv("CEILING_MESSAGE", "2000");
        vm.setEnv("CEILING_CHAIN_HOURLY", "5000");
        vm.setEnv("CEILING_NETUID_HOURLY", "2000");
        vm.setEnv("CEILING_BASKET_HOURLY", "2000");
        vm.setEnv("OUTPUT", OUTPUT);
    }

    function _timelock(address admin) internal returns (TimelockController) {
        address[] memory holders = new address[](1);
        holders[0] = makeAddr("safe");
        return new TimelockController(2 days, holders, holders, admin);
    }

    /// The script reads the process's environment, which tests that run in parallel would
    /// share: so one test runs the script in all its cases, one after the other.
    function test_TheDeploymentScript() public {
        _theDeploymentFileNamesTheBasketCodeByItsAddress();
        _onBaseTheOwnerMustBeATimelockWithoutAnotherAdmin();
    }

    /// The deployment file holds what the hub's `set_basket_token_code` takes: the address
    /// of the code that the portal clones for each basket.
    function _theDeploymentFileNamesTheBasketCodeByItsAddress() internal {
        script.run();
        string memory path = string.concat("deployments/", OUTPUT);
        string memory json = vm.readFile(path);
        vm.removeFile(path);
        Portal portal = Portal(payable(vm.parseJsonAddress(json, ".portal")));
        assertEq(vm.parseJsonAddress(json, ".basketTokenCode"), address(portal.basketCode()));
        assertEq(
            portal.basketTokenAddress(7),
            vm.computeCreate2Address(
                bytes32(uint256(7)),
                keccak256(
                    abi.encodePacked(
                        hex"3d602d80600a3d3981f3363d3d373d3d3d363d73",
                        vm.parseJsonAddress(json, ".basketTokenCode"),
                        hex"5af43d82803e903d91602b57fd5bf3"
                    )
                ),
                address(portal)
            )
        );
    }

    function _refusesOwnerOnBase(address owner) internal {
        vm.setEnv("OWNER", vm.toString(owner));
        vm.expectRevert(bytes("the owner is not a timelock with the least delay"));
        script.run();
        // The script stops at its revert; here the broadcast that it started goes on.
        vm.stopBroadcast();
    }

    /// On a public network the owner must be a timelock that nobody but itself administers.
    function _onBaseTheOwnerMustBeATimelockWithoutAnotherAdmin() internal {
        vm.chainId(8453);
        _refusesOwnerOnBase(address(new DelayOnly()));
        _refusesOwnerOnBase(address(new AnswersAnything()));
        _refusesOwnerOnBase(address(_timelock(deployer)));
        _refusesOwnerOnBase(address(_timelock(makeAddr("guardian"))));
        // A timelock without an admin passes: the script goes on and stops at the assets
        // that Base needs.
        vm.setEnv("OWNER", vm.toString(address(_timelock(address(0)))));
        vm.expectRevert(bytes("set USDC, USDS, SUSDS and PSM on a public network"));
        script.run();
        vm.stopBroadcast();
    }
}
