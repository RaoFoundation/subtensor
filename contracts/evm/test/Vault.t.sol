// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";

import {Vault} from "../src/Vault.sol";
import {Wire} from "../src/Wire.sol";
import {IPortal} from "../src/interfaces/IPortal.sol";
import {Fixture} from "./Fixture.sol";

contract VaultTest is Fixture {
    uint256 internal constant ONE_USDS = 1e18;

    function _depositUsds(address payer, uint256 amount, Wire.Destination memory destination)
        internal
        returns (uint64 nonce)
    {
        usds.mint(payer, amount);
        vm.startPrank(payer);
        usds.approve(address(vault), amount);
        nonce = vault.deposit(address(usds), amount, destination, 0, type(uint64).max);
        vm.stopPrank();
    }

    function test_ADepositOfUsdcBecomesSusdsAndAnOrderInDollars() public {
        uint64 nonce = deposit(alice, 250 * USDC, toTao(alice));
        assertEq(nonce, 0);
        // The vault holds sUSDS only.
        assertEq(stable.balanceOf(address(vault)), 0);
        assertEq(susds.balanceOf(address(vault)), 250 * ONE_USDS);
        assertEq(vault.holdings(), 250 * UNIT);
        Wire.Order memory order = lastOrder();
        assertEq(order.payer, alice);
        assertEq(order.amount, 250 * UNIT);
        assertEq(portal.escrowed(), 250 * UNIT);
        assertEq(portal.liabilities(), 250 * UNIT);
    }

    function test_ADepositOfUsdsCountsWholeBillionthsOfADollar() public {
        // 3 USDS and dust below a billionth of a dollar.
        _depositUsds(alice, 3 * ONE_USDS + 123, toTao(alice));
        assertEq(lastOrder().amount, 3 * UNIT);
        assertEq(portal.escrowed(), 3 * UNIT);
        // The dust stays with the vault, as surplus.
        assertGe(vault.holdings(), 3 * UNIT);
        // Less than a billionth of a dollar is no deposit.
        usds.mint(bob, 5);
        vm.startPrank(bob);
        usds.approve(address(vault), 5);
        vm.expectRevert(Vault.TooSmall.selector);
        vault.deposit(address(usds), 5, toTao(bob), 0, type(uint64).max);
        vm.stopPrank();
    }

    function test_TheVaultTakesOnlyItsStablecoins() public {
        vm.expectRevert(abi.encodeWithSelector(Vault.NotAccepted.selector, address(susds)));
        vault.deposit(address(susds), 1, toTao(alice), 0, type(uint64).max);
        vm.expectRevert(abi.encodeWithSelector(Vault.NotAccepted.selector, address(0xBEEF)));
        vault.setPayoutToken(address(0xBEEF));
    }

    function test_ADepositNeedsAnApprovalOfThePayer() public {
        stable.mint(alice, 100 * USDC);
        vm.prank(bob);
        vm.expectRevert();
        vault.deposit(address(stable), 100 * USDC, toTao(bob), 0, type(uint64).max);
        assertEq(stable.balanceOf(alice), 100 * USDC);
    }

    function test_APaymentLeavesInTheStablecoinThatTheRecipientChose() public {
        deposit(alice, 1_000 * USDC, toTao(alice));
        // The default is USDC.
        refundOrder(0, alice, 100 * UNIT);
        assertEq(stable.balanceOf(alice), 100 * USDC);
        // Bob takes USDS.
        vm.prank(bob);
        vault.setPayoutToken(address(usds));
        credit(Wire.ASSET_STABLE, 0, bob, 50 * UNIT, 0);
        assertEq(usds.balanceOf(bob), 50 * ONE_USDS);
        assertEq(stable.balanceOf(bob), 0);
        assertEq(portal.escrowed(), 850 * UNIT);
        assertEq(vault.holdings(), 850 * UNIT);
    }

    function test_OnlyThePortalReleases() public {
        deposit(alice, 100 * USDC, toTao(alice));
        vm.expectRevert(Vault.OnlyPortal.selector);
        vault.release(alice, UNIT, 0);
    }

    function test_ReleasesStayWithinTheLimitAndTheRestIsOwed() public {
        timelocked(
            address(vault), abi.encodeCall(vault.setReleaseLimit, (uint128(100 * UNIT), 1 days))
        );
        deposit(alice, 1_000 * USDC, toTao(alice));
        refundOrder(0, bob, 300 * UNIT);
        assertEq(stable.balanceOf(bob), 100 * USDC);
        assertEq(portal.owed(bob), 200 * UNIT);
        assertEq(portal.liabilities(), 900 * UNIT);
        skip(1 days);
        portal.claim(bob, 0);
        assertEq(stable.balanceOf(bob), 200 * USDC);
    }

    function test_TheOwnerTakesWhatTheVaultHoldsBeyondWhatThePortalOwes() public {
        deposit(alice, 1_000 * USDC, toTao(alice));
        assertEq(vault.surplus(), 0);
        // sUSDS earned: here, someone sends the vault 10 dollars of sUSDS.
        usds.mint(address(this), 10 * ONE_USDS);
        usds.approve(address(psm), 10 * ONE_USDS);
        psm.swapExactIn(address(usds), address(susds), 10 * ONE_USDS, 0, address(vault), 0);
        assertEq(vault.surplus(), 10 * UNIT);

        vm.expectRevert(Vault.OnlyOwner.selector);
        vault.sweepSurplus(bob, address(usds), 0);
        timelocked(
            address(vault), abi.encodeCall(vault.sweepSurplus, (bob, address(usds), uint256(UNIT)))
        );
        assertEq(usds.balanceOf(bob), 9 * ONE_USDS);
        assertEq(vault.holdings(), 1_001 * UNIT);
        assertEq(portal.liabilities(), 1_000 * UNIT);
    }

    function test_TheInterestGoesToTheHubAsThePortalsOwnOrder() public {
        deposit(alice, 1_000 * USDC, toTao(alice));
        vm.expectRevert(Vault.NoSurplus.selector);
        vault.reportInterest();
        // sUSDS earned 10 dollars.
        usds.mint(address(this), 10 * ONE_USDS);
        usds.approve(address(psm), 10 * ONE_USDS);
        psm.swapExactIn(address(usds), address(susds), 10 * ONE_USDS, 0, address(vault), 0);

        // Anyone sends it, less the margin; the portal is the payer.
        vm.prank(bob);
        uint64 nonce = vault.reportInterest();
        Wire.Order memory order = lastOrder();
        assertEq(order.nonce, nonce);
        assertEq(order.payer, address(portal));
        assertEq(order.source, Wire.ASSET_STABLE);
        assertEq(order.amount, 9 * UNIT);
        assertEq(order.destination, Wire.TO_INTEREST);
        assertEq(order.recipient, bytes32(0));
        // The portal owes it to the hub now: it is not sent twice.
        assertEq(portal.liabilities(), 1_009 * UNIT);
        vm.expectRevert(Vault.NoSurplus.selector);
        vault.reportInterest();

        // Refunded, it is surplus again, and nobody is owed it.
        refundOrder(nonce, address(portal), 9 * UNIT);
        assertEq(portal.liabilities(), 1_000 * UNIT);
        assertEq(portal.owed(address(portal)), 0);
        assertEq(vault.surplus(), 10 * UNIT);
    }

    /// A refunded report is surplus again, but anyone may send it again only after the
    /// cooldown: a hub that keeps refusing it costs the relayer one answer an hour at most.
    function test_AReportOfInterestWaitsForTheCooldown() public {
        deposit(alice, 1_000 * USDC, toTao(alice));
        usds.mint(address(this), 10 * ONE_USDS);
        usds.approve(address(psm), 10 * ONE_USDS);
        psm.swapExactIn(address(usds), address(susds), 10 * ONE_USDS, 0, address(vault), 0);
        assertEq(vault.interestCooldown(), 1 hours);
        uint64 nonce = vault.reportInterest();
        refundOrder(nonce, address(portal), 9 * UNIT);
        uint256 at = block.timestamp + 1 hours;
        vm.expectRevert(abi.encodeWithSelector(Vault.TooSoon.selector, at));
        vm.prank(bob);
        vault.reportInterest();
        skip(1 hours - 1);
        vm.expectRevert(abi.encodeWithSelector(Vault.TooSoon.selector, at));
        vault.reportInterest();
        skip(1);
        nonce = vault.reportInterest();
        assertEq(lastOrder().nonce, nonce);
        assertEq(lastOrder().amount, 9 * UNIT);

        // Only the owner moves the cooldown.
        vm.expectRevert(Vault.OnlyOwner.selector);
        vault.setInterestCooldown(0);
        refundOrder(nonce, address(portal), 9 * UNIT);
        timelocked(address(vault), abi.encodeCall(vault.setInterestCooldown, (3 days)));
        assertEq(vault.interestCooldown(), 3 days);
        // The timelock's two days passed since the last report: not three.
        vm.expectPartialRevert(Vault.TooSoon.selector);
        vault.reportInterest();
        skip(1 days);
        vault.reportInterest();
    }

    function test_InterestBelowTheLeastDepositWaits() public {
        deposit(alice, 1_000 * USDC, toTao(alice));
        Wire.Limits memory limits = portal.limits();
        limits.minDeposit = uint64(5 * UNIT);
        setLimits(limits);
        // sUSDS earned 2 dollars: less than the least of one deposit.
        usds.mint(address(this), 2 * ONE_USDS);
        usds.approve(address(psm), 2 * ONE_USDS);
        psm.swapExactIn(address(usds), address(susds), 2 * ONE_USDS, 0, address(vault), 0);
        vm.expectRevert(Vault.NoSurplus.selector);
        vault.reportInterest();
    }

    function test_NoPayerSendsAnOrderOfInterest() public {
        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(abi.encodeWithSelector(Wire.UnknownDestination.selector, 7));
        vault.deposit(
            address(stable),
            100 * USDC,
            Wire.Destination(Wire.TO_INTEREST, 0, bytes32(0), address(0)),
            0,
            type(uint64).max
        );
        vm.stopPrank();
    }

    function test_OnlyTheOwnerSetsTheLimitAndTheGuardian() public {
        vm.expectRevert(Vault.OnlyOwner.selector);
        vault.setReleaseLimit(1, 1);
        vm.expectRevert(Vault.OnlyOwner.selector);
        vault.setGuardian(bob);
        timelocked(address(vault), abi.encodeCall(vault.setGuardian, (bob)));
        assertEq(vault.guardian(), bob);
    }

    function test_TheGuardianStopsReleasesAndOnlyTheOwnerResumesThem() public {
        deposit(alice, 100 * USDC, toTao(alice));
        vm.prank(stranger);
        vm.expectRevert(Vault.OnlyGuardianOrOwner.selector);
        vault.pause();
        vm.prank(guardian);
        vault.pause();
        assertEq(vault.releasable(), 0);
        // A payment waits as owed.
        refundOrder(0, alice, 100 * UNIT);
        assertEq(portal.owed(alice), 100 * UNIT);
        vm.prank(guardian);
        vm.expectRevert(Vault.OnlyOwner.selector);
        vault.unpause();
        timelocked(address(vault), abi.encodeCall(vault.unpause, ()));
        portal.claim(alice, 0);
        assertEq(stable.balanceOf(alice), 100 * USDC);
    }

    function test_TheVaultIsNotBuiltWithoutItsFixedParts() public {
        address[] memory accepted = new address[](1);
        accepted[0] = address(stable);
        address[] memory none = new address[](0);
        IERC20 savings = IERC20(address(susds));
        IERC20 dollar = IERC20(address(usds));
        address owner = address(timelock);
        vm.expectRevert(Vault.ZeroAddress.selector);
        new Vault(IERC20(address(0)), psm, dollar, accepted, portal, owner, guardian, 0, 0);
        vm.expectRevert(Vault.ZeroAddress.selector);
        new Vault(savings, psm, dollar, accepted, IPortal(address(0)), owner, guardian, 0, 0);
        vm.expectRevert(Vault.ZeroAddress.selector);
        new Vault(savings, psm, dollar, accepted, portal, address(0), guardian, 0, 0);
        vm.expectRevert(Vault.ZeroAddress.selector);
        new Vault(savings, psm, dollar, none, portal, owner, guardian, 0, 0);
    }

    function test_ADollarAmountConvertsBothWays() public view {
        assertEq(vault.toDollars(address(stable), 1 * USDC), UNIT);
        assertEq(vault.toDollars(address(usds), ONE_USDS), UNIT);
        assertEq(vault.fromDollars(address(stable), UNIT), USDC);
        assertEq(vault.fromDollars(address(usds), UNIT), ONE_USDS);
        // USDC pays nothing below a millionth of a dollar.
        assertEq(vault.fromDollars(address(stable), 999), 0);
    }
}
