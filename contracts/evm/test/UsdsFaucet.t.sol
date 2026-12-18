// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Test} from "forge-std/Test.sol";

import {MockUsds} from "../src/mocks/MockUsds.sol";
import {IWardMintable, UsdsFaucet} from "../src/mocks/UsdsFaucet.sol";

contract UsdsFaucetTest is Test {
    MockUsds internal usds = new MockUsds();
    UsdsFaucet internal faucet = new UsdsFaucet(IWardMintable(address(usds)), 1_000e18, 1 hours);
    address internal alice = makeAddr("alice");

    function test_ADripMintsTheAmountToTheCaller() public {
        vm.prank(alice);
        faucet.drip();
        assertEq(usds.balanceOf(alice), 1_000e18);
    }

    function test_AnAddressWaitsBetweenDrips() public {
        vm.prank(alice);
        faucet.drip();
        vm.expectRevert(
            abi.encodeWithSelector(UsdsFaucet.TooSoon.selector, block.timestamp + 1 hours)
        );
        vm.prank(alice);
        faucet.drip();
        vm.warp(block.timestamp + 1 hours);
        vm.prank(alice);
        faucet.drip();
        assertEq(usds.balanceOf(alice), 2_000e18);
    }
}
