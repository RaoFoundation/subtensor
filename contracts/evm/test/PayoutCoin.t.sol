// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Portal} from "../src/Portal.sol";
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

    /// Alice deposits 100 USDC, the issuer blocks her, and the hub refunds the order in the
    /// coin she paid with, as the hub encodes every refund of a deposit.
    function refundToABlockedPayer() internal {
        uint64 order = deposit(alice, 100 * USDC, toTao(alice));
        stable.setBlocked(alice, true);
        mailbox.deliver(
            portal,
            HUB_DOMAIN,
            GATEWAY,
            creditBody(
                hubNonce++, Wire.ASSET_STABLE, USDC_COIN, alice, 100 * UNIT, true, order, true, 0
            )
        );
        assertEq(portal.owedIn(alice, USDC_COIN), 100 * UNIT);
    }

    function test_ACoinThatRefusesTheRecipientPaysInTheRecipientsChoice() public {
        refundToABlockedPayer();
        vm.prank(alice);
        vault.setPayoutToken(address(usds));
        vm.expectEmit(address(vault));
        emit Vault.Released(alice, address(usds), 100e18);
        assertEq(portal.claim(alice, USDC_COIN), 100 * UNIT);
        assertEq(usds.balanceOf(alice), 100e18);
        assertEq(stable.balanceOf(alice), 0);
        assertEq(portal.owedIn(alice, USDC_COIN), 0);
        assertEq(portal.totalOwed(), 0);
        assertEq(stable.balanceOf(address(vault)), 0);
        assertGe(vault.holdings(), portal.liabilities());
    }

    function test_ACoinThatRefusesARecipientWithoutAChoiceWaits() public {
        refundToABlockedPayer();
        // Alice chose nothing, or the coin that refuses her: the debt waits for her choice.
        assertEq(portal.claim(alice, USDC_COIN), 0);
        vm.prank(alice);
        vault.setPayoutToken(address(stable));
        assertEq(portal.claim(alice, USDC_COIN), 0);
        assertEq(portal.owedIn(alice, USDC_COIN), 100 * UNIT);
        assertEq(usds.balanceOf(alice), 0);
        assertEq(vault.releasable(), 1_000_000 * UNIT);
        assertGe(vault.holdings(), portal.liabilities());
    }

    /// A number that names no coin of the vault: an order may carry any (`Wire.check`).
    uint16 internal constant NO_COIN = 9;

    function test_ADeferredPaymentInAnUnknownCoinIsOwedInTheRecipientsChoice() public {
        vm.prank(guardian);
        vault.pause();
        deposit(stranger, 100 * USDC, toTao(stranger));
        bytes memory body = creditBody(
            hubNonce++, Wire.ASSET_STABLE, NO_COIN, bob, uint64(100 * UNIT), false, 0, false, 0
        );
        vm.expectEmit(address(portal));
        emit Portal.Credited(0, bob, Wire.ASSET_STABLE, 0, uint64(100 * UNIT), false, 0, false);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.owed(bob), 100 * UNIT);
        assertEq(portal.owedIn(bob, 0), 100 * UNIT);
        assertEq(portal.owedIn(bob, NO_COIN), 0);

        timelocked(address(vault), abi.encodeCall(vault.unpause, ()));
        vm.prank(bob);
        vault.setPayoutToken(address(usds));
        assertEq(portal.claim(bob, NO_COIN), 0);
        assertEq(portal.claim(bob, 0), 100 * UNIT);
        assertEq(usds.balanceOf(bob), 100e18);
        assertEq(portal.owed(bob), 0);
        assertEq(portal.totalOwed(), 0);
    }

    function test_ARefusedPaymentInAnUnknownCoinIsDeferredInTheRecipientsChoice() public {
        stable.setBlocked(bob, true);
        deposit(stranger, 100 * USDC, toTao(stranger));
        bytes memory body = creditBody(
            hubNonce++, Wire.ASSET_STABLE, NO_COIN, bob, uint64(100 * UNIT), false, 0, false, 0
        );
        vm.expectEmit(address(portal));
        emit Portal.PaymentDeferred(bob, 0, 100 * UNIT);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.owedIn(bob, 0), 100 * UNIT);
        stable.setBlocked(bob, false);
        assertEq(portal.claim(bob, 0), 100 * UNIT);
        assertEq(stable.balanceOf(bob), 100 * USDC);
    }

    function test_AListedAddressIsFrozenUnderItsChoiceForAnUnknownCoin() public {
        uint256 key = uint256(Wire.ASSET_STABLE) << 16;
        sanctions.setListed(bob, true);
        deposit(stranger, 100 * USDC, toTao(stranger));
        bytes memory body = creditBody(
            hubNonce++, Wire.ASSET_STABLE, NO_COIN, bob, uint64(100 * UNIT), false, 0, false, 0
        );
        vm.expectEmit(address(portal));
        emit Portal.Frozen(0, bob, Wire.ASSET_STABLE, 0, uint64(100 * UNIT));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, body);
        assertEq(portal.frozen(bob, key), 100 * UNIT);
        assertEq(portal.frozen(bob, key | NO_COIN), 0);
        assertEq(portal.totalFrozen(), 100 * UNIT);
    }

    function test_AKnownCoinKeepsItsNumberWhenThePaymentWaits() public {
        vm.prank(guardian);
        vault.pause();
        payIn(bob, uint64(10 * UNIT), USDC_COIN);
        payIn(bob, uint64(20 * UNIT), USDS_COIN);
        payIn(bob, uint64(40 * UNIT), USDS_COIN + 1);
        assertEq(portal.owedIn(bob, USDC_COIN), 10 * UNIT);
        assertEq(portal.owedIn(bob, USDS_COIN), 20 * UNIT);
        assertEq(portal.owedIn(bob, 0), 40 * UNIT);
    }

    /// An alpha token and a basket token use the same field for the netuid or basket's id.
    function test_ACreditOfATokenKeepsItsNetuid() public {
        sanctions.setListed(bob, true);
        credit(Wire.ASSET_ALPHA, NO_COIN, bob, 5 * UNIT, 0);
        assertEq(portal.frozen(bob, uint256(Wire.ASSET_ALPHA) << 16 | NO_COIN), 5 * UNIT);
    }

    /// What an earlier version of the portal kept under a number that names no coin is
    /// still paid by a claim with that number.
    function test_ADebtKeptUnderAnUnknownCoinIsStillPaid() public {
        deposit(stranger, 100 * USDC, toTao(stranger));
        vm.prank(guardian);
        vault.pause();
        payIn(bob, uint64(100 * UNIT), 0);
        moveDebt(bob, 0, NO_COIN);
        timelocked(address(vault), abi.encodeCall(vault.unpause, ()));
        assertEq(portal.claim(bob, 0), 0);
        assertEq(portal.claim(bob, NO_COIN), 100 * UNIT);
        assertEq(stable.balanceOf(bob), 100 * USDC);
        assertEq(portal.totalOwed(), 0);
    }

    /// What an earlier version froze under such a number is owed, once released, in the
    /// recipient's choice.
    function test_AReleaseOfFundsFrozenUnderAnUnknownCoinIsOwedInTheRecipientsChoice() public {
        uint256 key = uint256(Wire.ASSET_STABLE) << 16 | NO_COIN;
        address carol = makeAddr("carol");
        sanctions.setListed(bob, true);
        payIn(bob, uint64(100 * UNIT), 0);
        vm.record();
        portal.frozen(bob, key);
        (bytes32[] memory reads,) = vm.accesses(address(portal));
        vm.store(address(portal), reads[reads.length - 1], bytes32(uint256(100 * UNIT)));
        stable.setBlocked(carol, true);
        vm.startPrank(address(timelock));
        portal.scheduleRelease(bob, key, carol, 100 * UNIT);
        vm.warp(block.timestamp + portal.RELEASE_DELAY());
        portal.release(bob, key, carol, 100 * UNIT);
        vm.stopPrank();
        assertEq(portal.owedIn(carol, 0), 100 * UNIT);
        assertEq(portal.owedIn(carol, NO_COIN), 0);
        stable.setBlocked(carol, false);
        assertEq(portal.claim(carol, 0), 100 * UNIT);
        assertEq(stable.balanceOf(carol), 100 * USDC);
    }

    /// Rewrites `owedIn` of `who` as if the debt in `from` had been recorded in `to`.
    function moveDebt(address who, uint16 from, uint16 to) internal {
        vm.record();
        portal.owedIn(who, from);
        (bytes32[] memory reads,) = vm.accesses(address(portal));
        bytes32 fromSlot = reads[reads.length - 1];
        vm.record();
        portal.owedIn(who, to);
        (reads,) = vm.accesses(address(portal));
        vm.store(address(portal), reads[reads.length - 1], vm.load(address(portal), fromSlot));
        vm.store(address(portal), fromSlot, 0);
    }
}
