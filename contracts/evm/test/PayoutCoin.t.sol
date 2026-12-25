// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Vault} from "../src/Vault.sol";
import {Wire} from "../src/Wire.sol";
import {Fixture} from "./Fixture.sol";

/// The stablecoin of a payment travels with the order: a seller names it in the sale, a
/// payer's deposit names the coin it paid in, and the hub's credit carries it back.
contract PayoutCoinTest is Fixture {
    uint16 internal constant USDC_COIN = 1;
    uint16 internal constant USDS_COIN = 2;

    function toStableIn(address to, uint16 coin) internal pure returns (Wire.Destination memory) {
        return Wire.Destination(Wire.TO_STABLE, coin, bytes32(uint256(uint160(to))), address(0));
    }

    function payIn(address to, uint64 amount, uint16 coin) internal {
        // Escrow for the payment: a deposit of someone else.
        deposit(stranger, amount * 1e6 / UNIT, toTao(stranger));
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            creditBody(hubNonce++, Wire.ASSET_STABLE, coin, to, amount, false, 0, false, 0)
        );
    }

    function test_TheVaultNumbersItsCoinsFromOne() public view {
        assertEq(vault.tokenCount(), 2);
        assertEq(vault.coinOf(address(stable)), USDC_COIN);
        assertEq(vault.coinOf(address(usds)), USDS_COIN);
    }

    function test_ASaleNamesItsCoinInTheOrder() public {
        credit(Wire.ASSET_TAO, 0, alice, uint64(UNIT), 0);
        vm.prank(alice);
        tao.sell(uint64(UNIT), toStableIn(alice, USDS_COIN), 0, type(uint64).max);
        Wire.Order memory order = lastOrder();
        assertEq(order.destination, Wire.TO_STABLE);
        assertEq(order.destinationNetuid, USDS_COIN);
    }

    function test_ADepositNamesTheCoinItPaidIn() public {
        deposit(alice, 10 * USDC, toTao(alice));
        assertEq(lastOrder().sourceNetuid, USDC_COIN);
    }

    function test_ACreditPaysInTheCoinItNames() public {
        payIn(bob, uint64(100 * UNIT), USDS_COIN);
        assertEq(usds.balanceOf(bob), 100e18);
        assertEq(stable.balanceOf(bob), 0);
        payIn(bob, uint64(50 * UNIT), USDC_COIN);
        assertEq(stable.balanceOf(bob), 50 * USDC);
    }

    function test_ACreditWithoutACoinPaysInTheRecipientsChoice() public {
        vm.prank(bob);
        vault.setPayoutToken(address(usds));
        payIn(bob, uint64(10 * UNIT), 0);
        assertEq(usds.balanceOf(bob), 10e18);
        // A number that names no coin is the same as none.
        payIn(bob, uint64(10 * UNIT), 9);
        assertEq(usds.balanceOf(bob), 20e18);
    }

    function test_APsmWithoutTheCoinPaysInUsds() public {
        psm.setDry(address(stable), true);
        deposit(stranger, 30 * USDC, toTao(stranger));
        vm.expectEmit(address(vault));
        emit Vault.PaidInUsds(bob, address(stable), 30 * UNIT);
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            creditBody(
                hubNonce++, Wire.ASSET_STABLE, USDC_COIN, bob, uint64(30 * UNIT), false, 0, false, 0
            )
        );
        assertEq(stable.balanceOf(bob), 0);
        assertEq(usds.balanceOf(bob), 30e18);
    }

    function test_WhatWaitsForTheAllowanceIsKeptByCoin() public {
        timelocked(
            address(vault), abi.encodeCall(vault.setReleaseLimit, (uint128(40 * UNIT), 1 days))
        );
        payIn(bob, uint64(30 * UNIT), USDS_COIN);
        payIn(bob, uint64(30 * UNIT), USDC_COIN);
        assertEq(portal.owed(bob), 20 * UNIT);
        assertEq(portal.owedIn(bob, USDC_COIN), 20 * UNIT);
        skip(1 days);
        portal.claim(bob, USDC_COIN);
        assertEq(stable.balanceOf(bob), 30 * USDC);
        assertEq(usds.balanceOf(bob), 30e18);
        assertEq(portal.owed(bob), 0);
    }
}
