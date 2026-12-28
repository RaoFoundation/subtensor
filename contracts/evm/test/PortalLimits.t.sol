// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {
    OwnableUpgradeable
} from "@openzeppelin/contracts-upgradeable/access/OwnableUpgradeable.sol";

import {Portal} from "../src/Portal.sol";
import {RateLimit} from "../src/RateLimit.sol";
import {Wire} from "../src/Wire.sol";
import {Fixture} from "./Fixture.sol";

/// @notice A portal as it is deployed: with the limits that every chain starts with on the
/// hub, and a hard ceiling of ten times those.
contract PortalLimitsTest is Fixture {
    event LimitsSet(uint64 indexed nonce, uint64 version, Wire.Limits limits);
    event NetuidLimitSet(
        uint64 indexed nonce, uint64 version, uint16 indexed netuid, bool own, uint64 hourly
    );
    event CeilingSet(Portal.Ceiling ceiling);

    /// One dollar, as the hub and the limits count it.
    uint64 internal constant DOLLAR = 1e9;
    uint16 internal constant LIUM = 51;
    bytes32 internal constant SERVICE = keccak256("service");

    function startsWithWideLimits() internal pure override returns (bool) {
        return false;
    }

    function initialCeiling() internal pure override returns (Portal.Ceiling memory) {
        return Portal.Ceiling({
            escrowCap: 500_000 * DOLLAR,
            perMessage: 20_000 * DOLLAR,
            chainHourly: 50_000 * DOLLAR,
            netuidHourly: 20_000 * DOLLAR,
            basketHourly: 20_000 * DOLLAR
        });
    }

    function phaseOne() internal pure returns (Wire.Limits memory) {
        return Wire.Limits({
            escrowCap: 50_000 * DOLLAR,
            perMessage: 2_000 * DOLLAR,
            chainHourly: 5_000 * DOLLAR,
            netuidHourly: 2_000 * DOLLAR,
            minDeposit: 5 * DOLLAR,
            basketHourly: 2_000 * DOLLAR
        });
    }

    /// Limits in whole dollars, with deposits of five dollars or more. A basket has the
    /// hourly rate of a subnet.
    function dollars(uint64 escrowCap, uint64 perMessage, uint64 chainHourly, uint64 netuidHourly)
        internal
        pure
        returns (Wire.Limits memory)
    {
        return Wire.Limits({
            escrowCap: escrowCap * DOLLAR,
            perMessage: perMessage * DOLLAR,
            chainHourly: chainHourly * DOLLAR,
            netuidHourly: netuidHourly * DOLLAR,
            minDeposit: 5 * DOLLAR,
            basketHourly: netuidHourly * DOLLAR
        });
    }

    function credits(address beneficiary) internal pure returns (Wire.Destination memory) {
        return toCredits(LIUM, SERVICE, beneficiary);
    }

    /// `payer` tries to deposit `amount` of the stablecoin for `destination`; the portal
    /// refuses with `reason`, and the payer keeps the stablecoin.
    function refused(
        address payer,
        uint256 amount,
        Wire.Destination memory destination,
        bytes memory reason
    ) internal {
        uint256 held = stable.balanceOf(payer);
        uint256 locked = vault.holdings();
        uint64 orders = portal.nextOrder();
        stable.mint(payer, amount);
        vm.startPrank(payer);
        stable.approve(address(vault), amount);
        vm.expectRevert(reason);
        vault.deposit(address(stable), amount, destination, 0, type(uint64).max);
        vm.stopPrank();
        assertEq(stable.balanceOf(payer), held + amount);
        assertEq(vault.holdings(), locked);
        assertEq(portal.nextOrder(), orders);
    }

    function rateLimited(uint256 amount, uint256 available) internal pure returns (bytes memory) {
        return abi.encodeWithSelector(RateLimit.RateLimited.selector, amount, available);
    }

    function assertLimits(Wire.Limits memory actual, Wire.Limits memory expected) internal pure {
        assertEq(abi.encode(actual), abi.encode(expected));
    }

    function most(Wire.Destination memory destination) internal view returns (uint256 amount) {
        (, amount) = portal.depositBounds(destination);
    }

    // ---------------------------------------------------------------- the first limits

    function test_APortalStartsWithTheHubsFirstLimits() public view {
        assertLimits(portal.limits(), phaseOne());
        assertEq(portal.limitsVersion(), 0);
        assertEq(portal.netuidHourly(LIUM), 2_000 * DOLLAR);
        assertEq(portal.LIMIT_PERIOD(), 3600);
        (uint256 least, uint256 mostNow) = portal.depositBounds(toTao(alice));
        assertEq(least, 5 * UNIT);
        assertEq(mostNow, 2_000 * UNIT);
    }

    function test_ADepositBelowTheLeastOrAboveTheMostIsNotTaken() public {
        refused(
            alice,
            5 * USDC - 1,
            toTao(alice),
            abi.encodeWithSelector(Portal.DepositTooSmall.selector, 5 * DOLLAR - 1000, 5 * DOLLAR)
        );
        deposit(alice, 5 * USDC, toTao(alice));
        refused(
            alice,
            2_000 * USDC + 1,
            toTao(alice),
            abi.encodeWithSelector(
                Portal.DepositTooLarge.selector, 2_000 * uint256(DOLLAR) + 1000, 2_000 * DOLLAR
            )
        );
        deposit(alice, 2_000 * USDC, toTao(alice));
    }

    // ---------------------------------------------------------------- the hourly rates

    function test_TheChainsHourlyRateRefillsEvenlyOverAnHour() public {
        // 5,000 dollars an hour, whatever the deposits are for.
        deposit(alice, 2_000 * USDC, toTao(alice));
        deposit(alice, 2_000 * USDC, credits(alice));
        deposit(bob, 1_000 * USDC, toAlpha(CHUTES, bob));
        refused(alice, 5 * USDC, toTao(alice), rateLimited(5 * DOLLAR, 0));
        assertEq(most(toTao(alice)), 0);

        // A tenth of an hour gives back a tenth of the rate.
        skip(6 minutes);
        assertEq(most(toTao(alice)), 500 * UNIT);
        refused(
            alice,
            500 * USDC + 1,
            toTao(alice),
            rateLimited(500 * uint256(DOLLAR) + 1000, 500 * DOLLAR)
        );
        deposit(alice, 500 * USDC, toTao(alice));

        skip(1 hours);
        assertEq(most(toTao(alice)), 2_000 * UNIT);
    }

    function test_EachSubnetHasItsOwnHourlyRate() public {
        // 2,000 dollars an hour for a subnet's token. Credits at the subnet use only the
        // chain's rate: the hub counts them under the subnet's market.
        deposit(alice, 500 * USDC, credits(alice));
        deposit(alice, 2_000 * USDC, toAlpha(LIUM, alice));
        refused(alice, 5 * USDC, toAlpha(LIUM, alice), rateLimited(5 * DOLLAR, 0));
        assertEq(most(toAlpha(LIUM, alice)), 0);
        assertEq(most(credits(alice)), 2_000 * UNIT);

        // Another subnet has its own window, and a deposit that names none uses only
        // the chain's.
        assertEq(most(toAlpha(CHUTES, alice)), 2_000 * UNIT);
        deposit(alice, 2_000 * USDC, toAlpha(CHUTES, alice));
        deposit(alice, 500 * USDC, toTao(alice));
        // The chain's rate is used up now.
        assertEq(most(credits(alice)), 0);
        skip(30 minutes);
        assertEq(most(toAlpha(LIUM, alice)), 1_000 * UNIT);
        assertEq(most(toTao(alice)), 2_000 * UNIT);
    }

    /// A deposit that the hub refunds counted for nothing on the hub. It gives back what
    /// it used here: of the chain's rate, of the subnet's rate and of the escrow.
    function test_ARefundGivesBackWhatTheDepositUsed() public {
        uint64 first = deposit(alice, 2_000 * USDC, toAlpha(LIUM, alice));
        deposit(alice, 2_000 * USDC, toTao(alice));
        uint64 third = deposit(alice, 1_000 * USDC, toTao(alice));
        assertEq(most(toAlpha(LIUM, alice)), 0);
        assertEq(most(toTao(alice)), 0);
        assertEq(portal.escrowed(), 5_000 * UNIT);

        refundOrder(first, alice, 2_000 * DOLLAR);
        assertEq(stable.balanceOf(alice), 2_000 * USDC);
        assertEq(portal.escrowed(), 3_000 * UNIT);
        assertEq(most(toAlpha(LIUM, alice)), 2_000 * UNIT);
        // A refund of a deposit that named no subnet gives back the chain's rate alone.
        deposit(alice, 2_000 * USDC, toAlpha(LIUM, alice));
        refundOrder(third, alice, 1_000 * DOLLAR);
        assertEq(most(toTao(alice)), 1_000 * UNIT);
        assertEq(most(toAlpha(LIUM, alice)), 0);

        // A payment that is not a refund gives back nothing: what the hub pays for a
        // sale is not a deposit undone.
        deposit(alice, 1_000 * USDC, toTao(alice));
        credit(Wire.ASSET_STABLE, 0, bob, 500 * DOLLAR, 0);
        assertEq(most(toTao(alice)), 0);
        assertEq(portal.escrowed(), 4_500 * UNIT);
    }

    /// A validator basket has an hourly rate of its own, as a subnet has. A basket and a
    /// subnet of the same number are not the same thing.
    function test_EachBasketHasItsOwnHourlyRate() public {
        uint16 beta = 7;
        deposit(alice, 2_000 * USDC, toBasket(beta, alice));
        refused(alice, 5 * USDC, toBasket(beta, alice), rateLimited(5 * DOLLAR, 0));
        assertEq(most(toBasket(beta, alice)), 0);
        // Another basket, and the subnet of the same number, have their own windows.
        assertEq(most(toBasket(8, alice)), 2_000 * UNIT);
        assertEq(most(toAlpha(beta, alice)), 2_000 * UNIT);
        uint64 order = deposit(alice, 2_000 * USDC, toAlpha(beta, alice));

        // A refund gives back what the deposit used: here of the subnet, not the basket.
        refundOrder(order, alice, 2_000 * DOLLAR);
        assertEq(most(toAlpha(beta, alice)), 2_000 * UNIT);
        assertEq(most(toBasket(beta, alice)), 0);
        // The hub's rate for baskets, under the ceiling's.
        setLimits(wideLimits());
        skip(1 hours);
        assertEq(most(toBasket(beta, alice)), 20_000 * UNIT);
    }

    function test_ARefundOfADepositForABasketGivesBackItsRate() public {
        uint64 order = deposit(alice, 2_000 * USDC, toBasket(7, alice));
        assertEq(most(toBasket(7, alice)), 0);
        refundOrder(order, alice, 2_000 * DOLLAR);
        assertEq(most(toBasket(7, alice)), 2_000 * UNIT);
    }

    function test_ARefundNeverGivesBackMoreThanIsInUse() public {
        uint64 order = deposit(alice, 2_000 * USDC, toAlpha(LIUM, alice));
        // The window has refilled in full when the refund arrives.
        skip(2 hours);
        refundOrder(order, alice, 2_000 * DOLLAR);
        assertEq(most(toAlpha(LIUM, alice)), 2_000 * UNIT);
        deposit(alice, 2_000 * USDC, toAlpha(LIUM, alice));
        assertEq(most(toAlpha(LIUM, alice)), 0);
    }

    function test_ALowerRateHoldsFromTheMomentItArrives() public {
        deposit(alice, 2_000 * USDC, toTao(alice));
        skip(30 minutes);
        // At 5,000 an hour, half an hour gave back all of it. The hub lowers the rate to
        // 1,000 an hour: what is in use is given back at the slower rate, for the whole
        // time since the window was last used.
        setLimits(dollars(50_000, 2_000, 1_000, 2_000));
        assertEq(most(toTao(alice)), 0);
        refused(alice, 5 * USDC, toTao(alice), rateLimited(5 * DOLLAR, 0));
        skip(30 minutes);
        // 2,000 less the 1,000 that an hour gives back are still in use.
        assertEq(most(toTao(alice)), 0);
        skip(1 hours);
        assertEq(most(toTao(alice)), 1_000 * UNIT);
    }

    /// Whatever is deposited and whenever, no hour takes in more than the rate allows:
    /// what the window was holding when the hour began, and the rate once over.
    function testFuzz_NoHourTakesInMoreThanTheRate(
        uint32[12] calldata amounts,
        uint16[12] calldata waits
    ) public {
        setLimits(dollars(50_000_000, 2_000, 5_000, 5_000));
        uint256 start = vm.getBlockTimestamp();
        uint256[] memory at = new uint256[](amounts.length);
        uint256[] memory taken = new uint256[](amounts.length);
        for (uint256 i = 0; i < amounts.length; ++i) {
            skip(bound(waits[i], 0, 20 minutes));
            uint256 amount = bound(amounts[i], 5, 2_000) * USDC;
            (, uint256 room) = portal.depositBounds(toTao(alice));
            at[i] = vm.getBlockTimestamp() - start;
            if (amount * 1000 > room) {
                // The room is in whole units of the stablecoin, rounded down.
                stable.mint(alice, amount);
                vm.startPrank(alice);
                stable.approve(address(vault), amount);
                vm.expectPartialRevert(RateLimit.RateLimited.selector);
                vault.deposit(address(stable), amount, toTao(alice), 0, type(uint64).max);
                vm.stopPrank();
            } else {
                deposit(alice, amount, toTao(alice));
                taken[i] = amount;
            }
        }
        // Every window of one hour that starts at a deposit.
        for (uint256 i = 0; i < amounts.length; ++i) {
            uint256 sum;
            for (uint256 j = i; j < amounts.length && at[j] < at[i] + 1 hours; ++j) {
                sum += taken[j];
            }
            assertLe(sum, 2 * 5_000 * USDC);
        }
    }

    // ---------------------------------------------------------------- the escrow

    function test_ThePortalHoldsNoMoreInEscrowThanTheCap() public {
        setLimits(dollars(5_000, 2_000, 1_000_000, 1_000_000));
        deposit(alice, 2_000 * USDC, toTao(alice));
        deposit(alice, 2_000 * USDC, toTao(alice));
        refused(
            alice,
            1_000 * USDC + 1,
            toTao(alice),
            abi.encodeWithSelector(
                Portal.EscrowCapExceeded.selector, 5_000 * uint256(DOLLAR) + 1000, 5_000 * DOLLAR
            )
        );
        deposit(alice, 1_000 * USDC, toTao(alice));
        assertEq(portal.escrowed(), 5_000 * UNIT);
        assertEq(most(toTao(alice)), 0);

        // What the hub has the portal pay out leaves the escrow, when the hub says so:
        // the stablecoin that the vault still owes is not in escrow.
        vm.prank(guardian);
        vault.pause();
        credit(Wire.ASSET_STABLE, 0, bob, 1_500 * DOLLAR, 0);
        assertEq(portal.owed(bob), 1_500 * UNIT);
        assertEq(portal.escrowed(), 3_500 * UNIT);
        assertEq(most(toTao(alice)), 1_500 * UNIT);

        // The stablecoin that someone sends to the vault is not in escrow, and takes
        // nobody's room.
        stable.mint(address(vault), 1_000_000 * USDC);
        assertEq(most(toTao(alice)), 1_500 * UNIT);
    }

    /// The hub never has a portal pay out more than was locked at it. A message that
    /// does is not the hub's, or the hub is wrong: the portal does not carry it out.
    function test_ThePortalPaysOutNoMoreThanIsInEscrow() public {
        deposit(alice, 100 * USDC, toTao(alice));
        // The vault holds more than is in escrow: someone sent it the stablecoin.
        stable.mint(address(vault), 900 * USDC);

        bytes memory tooMuch = creditBody(
            hubNonce, Wire.ASSET_STABLE, 0, bob, 100 * DOLLAR + 1000, false, 0, false, 0
        );
        vm.expectRevert(
            abi.encodeWithSelector(Portal.NotInEscrow.selector, 100 * DOLLAR + 1000, 100 * DOLLAR)
        );
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, tooMuch);
        assertFalse(portal.processed(hubNonce));
        assertEq(stable.balanceOf(bob), 0);

        credit(Wire.ASSET_STABLE, 0, bob, 100 * DOLLAR, 0);
        assertEq(stable.balanceOf(bob), 100 * USDC);
        assertEq(portal.escrowed(), 0);
    }

    // ---------------------------------------------------------------- the hub's messages

    function test_TheHubSetsTheLimitsAndThePortalKeepsTheNewest() public {
        Wire.Limits memory second = dollars(40_000, 1_000, 4_000, 500);
        second.minDeposit = 5 * DOLLAR;
        Wire.Limits memory third = dollars(30_000, 900, 3_000, 400);

        // Version 2 arrives before version 1.
        vm.expectEmit(address(portal));
        emit LimitsSet(1, 2, second);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, limitsBody(1, 2, second));
        assertLimits(portal.limits(), second);
        assertEq(portal.limitsVersion(), 2);

        // Version 1 arrives late. It is carried out once, and changes nothing.
        bytes memory late = limitsBody(0, 1, dollars(1, 1, 1, 1));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, late);
        assertTrue(portal.processed(0));
        assertLimits(portal.limits(), second);
        vm.expectRevert(abi.encodeWithSelector(Portal.AlreadyProcessed.selector, 0));
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, late);

        // The hub says version 2 again in another message: nothing changes.
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, limitsBody(2, 2, dollars(9, 9, 9, 9)));
        assertLimits(portal.limits(), second);

        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, limitsBody(3, 3, third));
        assertLimits(portal.limits(), third);
        assertEq(portal.limitsVersion(), 3);

        // The new limits hold for the next deposit.
        refused(
            alice,
            900 * USDC + 1,
            toTao(alice),
            abi.encodeWithSelector(
                Portal.DepositTooLarge.selector, 900 * uint256(DOLLAR) + 1000, 900 * DOLLAR
            )
        );
        deposit(alice, 400 * USDC, toAlpha(LIUM, alice));
        refused(alice, 5 * USDC, toAlpha(LIUM, alice), rateLimited(5 * DOLLAR, 0));
    }

    function test_TheLeastOfOneDepositIsTheHubs() public {
        Wire.Limits memory limits = phaseOne();
        limits.minDeposit = 25 * DOLLAR + 1;
        setLimits(limits);
        // The least is in the stablecoin's units, rounded up.
        (uint256 least,) = portal.depositBounds(toTao(alice));
        assertEq(least, 25 * UNIT + 1);
        refused(
            alice,
            25 * USDC,
            toTao(alice),
            abi.encodeWithSelector(Portal.DepositTooSmall.selector, 25 * DOLLAR, 25 * DOLLAR + 1)
        );
        deposit(alice, 25 * USDC + 1, toTao(alice));

        // No least at all, if the hub says so.
        limits.minDeposit = 0;
        setLimits(limits);
        deposit(alice, 1, toTao(alice));
    }

    function test_TheHubGivesASubnetARateOfItsOwn() public {
        vm.expectEmit(address(portal));
        emit NetuidLimitSet(0, 1, LIUM, true, 300 * DOLLAR);
        setNetuidLimit(LIUM, true, 300 * DOLLAR);
        assertEq(portal.netuidHourly(LIUM), 300 * DOLLAR);
        assertEq(portal.netuidHourly(CHUTES), 2_000 * DOLLAR);
        // The chain's limits are as they were, and so is their version.
        assertLimits(portal.limits(), phaseOne());
        assertEq(portal.limitsVersion(), 0);

        deposit(alice, 300 * USDC, toAlpha(LIUM, alice));
        refused(alice, 5 * USDC, toAlpha(LIUM, alice), rateLimited(5 * DOLLAR, 0));
        deposit(alice, 2_000 * USDC, toAlpha(CHUTES, alice));

        // An older rate of the subnet that arrives late changes nothing.
        mailbox.deliver(
            portal, HUB_DOMAIN, GATEWAY, netuidLimitBody(hubNonce++, 0, LIUM, true, 9_000 * DOLLAR)
        );
        assertEq(portal.netuidHourly(LIUM), 300 * DOLLAR);

        // The subnet has the rate of every subnet again.
        setNetuidLimit(LIUM, false, 0);
        assertEq(portal.netuidHourly(LIUM), 2_000 * DOLLAR);
        // And that rate follows the chain's limits.
        setLimits(dollars(50_000, 2_000, 5_000, 700));
        assertEq(portal.netuidHourly(LIUM), 700 * DOLLAR);
        assertEq(portal.netuidHourly(CHUTES), 700 * DOLLAR);
    }

    /// Credits name the subnet that lives at a netuid now; a rate of the hub names a
    /// market, and a netuid registered again keeps its old market's id until the new
    /// subnet's market opens under another. The hub counts credits under the subnet's
    /// market, so this portal counts them under the chain's rate alone: here the old
    /// market at LIUM is shut, and credits at the new subnet there are still taken.
    function test_CreditsUseOnlyTheChainsRate() public {
        setNetuidLimit(LIUM, true, 0);
        assertEq(most(toAlpha(LIUM, alice)), 0);
        refused(alice, 5 * USDC, toAlpha(LIUM, alice), rateLimited(5 * DOLLAR, 0));

        assertEq(most(credits(alice)), 2_000 * UNIT);
        uint64 order = deposit(alice, 2_000 * USDC, credits(alice));
        deposit(alice, 2_000 * USDC, credits(alice));
        // The chain's rate holds for credits as for anything else.
        assertEq(most(credits(alice)), 1_000 * UNIT);
        deposit(alice, 1_000 * USDC, credits(alice));
        refused(alice, 5 * USDC, credits(alice), rateLimited(5 * DOLLAR, 0));

        // A refund of credits gives back the chain's rate, and no subnet's.
        setNetuidLimit(LIUM, false, 0);
        refundOrder(order, alice, 2_000 * DOLLAR);
        assertEq(most(credits(alice)), 2_000 * UNIT);
        assertEq(most(toAlpha(LIUM, alice)), 2_000 * UNIT);
        deposit(alice, 2_000 * USDC, toAlpha(LIUM, alice));
        assertEq(most(toAlpha(LIUM, alice)), 0);
    }

    function test_OnlyTheHubSetsLimits() public {
        bytes memory body = limitsBody(0, 1, wideLimits());
        for (uint256 i = 0; i < 4; ++i) {
            address caller = [stranger, guardian, multisig, address(timelock)][i];
            vm.prank(caller);
            vm.expectRevert(Portal.OnlyMailbox.selector);
            portal.handle(HUB_DOMAIN, GATEWAY, body);
        }
        vm.expectRevert(abi.encodeWithSelector(Portal.NotTheHub.selector, 1, GATEWAY));
        mailbox.deliver(portal, 1, GATEWAY, body);
        bytes32 other = bytes32(uint256(0xBAD));
        vm.expectRevert(abi.encodeWithSelector(Portal.NotTheHub.selector, HUB_DOMAIN, other));
        mailbox.deliver(portal, HUB_DOMAIN, other, body);
        assertLimits(portal.limits(), phaseOne());
    }

    // ---------------------------------------------------------------- the hard ceiling

    /// A message of the hub lifts no limit above the portal's own ceiling: not the hub's
    /// admin by mistake, and not a forged message.
    function test_NoLimitOfTheHubIsAboveTheCeiling() public {
        setLimits(wideLimits());
        setNetuidLimit(LIUM, true, WIDE);
        Wire.Limits memory capped = dollars(500_000, 20_000, 50_000, 20_000);
        capped.minDeposit = 0;
        assertLimits(portal.limits(), capped);
        assertEq(portal.netuidHourly(LIUM), 20_000 * DOLLAR);
        // What the hub said is on record as it said it.
        (uint64 escrowCap,,,,,) = portal.hubLimits();
        assertEq(escrowCap, WIDE);

        refused(
            alice,
            20_000 * USDC + 1,
            toTao(alice),
            abi.encodeWithSelector(
                Portal.DepositTooLarge.selector, 20_000 * uint256(DOLLAR) + 1000, 20_000 * DOLLAR
            )
        );
        deposit(alice, 20_000 * USDC, toAlpha(LIUM, alice));
        refused(alice, 5 * USDC, toAlpha(LIUM, alice), rateLimited(5 * DOLLAR, 0));
        deposit(alice, 20_000 * USDC, toTao(alice));
        deposit(alice, 10_000 * USDC, toTao(alice));
        refused(alice, 5 * USDC, toTao(alice), rateLimited(5 * DOLLAR, 0));
    }

    function test_ALimitBelowTheCeilingIsTheHubs() public {
        setLimits(dollars(60_000, 3_000, 6_000, 2_500));
        assertLimits(portal.limits(), dollars(60_000, 3_000, 6_000, 2_500));
    }

    function test_OnlyTheOwnerMovesTheCeilingAndAfterTheDelay() public {
        Portal.Ceiling memory higher = Portal.Ceiling(WIDE, WIDE, WIDE, WIDE, WIDE);
        for (uint256 i = 0; i < 3; ++i) {
            address caller = [stranger, guardian, multisig][i];
            vm.prank(caller);
            vm.expectRevert(
                abi.encodeWithSelector(
                    OwnableUpgradeable.OwnableUnauthorizedAccount.selector, caller
                )
            );
            portal.setCeiling(higher);
        }

        bytes memory change = abi.encodeCall(portal.setCeiling, (higher));
        vm.startPrank(multisig);
        timelock.schedule(address(portal), 0, change, bytes32(0), bytes32(0), 48 hours);
        skip(48 hours - 1);
        vm.expectRevert();
        timelock.execute(address(portal), 0, change, bytes32(0), bytes32(0));
        skip(1);
        vm.expectEmit(address(portal));
        emit CeilingSet(higher);
        timelock.execute(address(portal), 0, change, bytes32(0), bytes32(0));
        vm.stopPrank();

        setLimits(wideLimits());
        assertLimits(portal.limits(), wideLimits());
    }

    function test_ALowerCeilingHoldsAtOnce() public {
        deposit(alice, 1_500 * USDC, toTao(alice));
        timelocked(
            address(portal),
            abi.encodeCall(
                portal.setCeiling,
                (Portal.Ceiling(
                        2_000 * DOLLAR,
                        1_000 * DOLLAR,
                        5_000 * DOLLAR,
                        2_000 * DOLLAR,
                        2_000 * DOLLAR
                    ))
            )
        );
        // 48 hours passed: the hourly windows are full again. The escrow is not.
        assertEq(most(toTao(alice)), 500 * UNIT);
        refused(
            alice,
            1_000 * USDC + 1,
            toTao(alice),
            abi.encodeWithSelector(
                Portal.DepositTooLarge.selector, 1_000 * uint256(DOLLAR) + 1000, 1_000 * DOLLAR
            )
        );
        deposit(alice, 500 * USDC, toTao(alice));
    }

    // ---------------------------------------------------------------- what a deposit can be

    function test_NothingCanBeDepositedWhileThePortalTakesNoOrder() public {
        assertEq(most(toTao(alice)), 2_000 * UNIT);
        vm.prank(guardian);
        portal.pause();
        (uint256 least, uint256 mostNow) = portal.depositBounds(toTao(alice));
        assertEq(least, 5 * UNIT);
        assertEq(mostNow, 0);
    }

    // ---------------------------------------------------------------- refunds after a rate cut

    /// The hub's chain window, modelled with the same algorithm in seconds. The hub never
    /// counts a deposit that it refunds, so the model holds only the deposits it settles.
    RateLimit.Window internal hubModel;

    function hubSettles(uint64 hourly, uint64 amount) internal {
        RateLimit.consumeUnder(hubModel, hourly, 1 hours, amount);
    }

    /// The portal is never looser than the hub on the same deposits.
    function assertNoLooserThanTheHub(uint64 hourly) internal view {
        (, uint256 portalMost) = portal.depositBounds(toTao(bob));
        uint256 hubMost = RateLimit.availableUnder(hubModel, hourly, 1 hours, block.timestamp);
        if (hubMost > 2_000 * DOLLAR) hubMost = 2_000 * DOLLAR;
        assertLe(portalMost, hubMost, "the portal admits what the hub refunds");
    }

    /// A deposit drained at 5,000 an hour; the rate fell to 1,000 before its refund
    /// arrived. The refund frees no more than the window still counts of it.
    function test_ARefundAfterALowerRateFreesNoMoreThanTheWindowCounts() public {
        uint64 a = deposit(alice, 2_000 * USDC, toTao(alice));
        skip(300);
        deposit(bob, 2_000 * USDC, toTao(bob));
        deposit(bob, 1_000 * USDC, toTao(bob));
        hubSettles(5_000 * DOLLAR, 2_000 * DOLLAR);
        hubSettles(5_000 * DOLLAR, 1_000 * DOLLAR);
        setLimits(dollars(50_000, 2_000, 1_000, 2_000));
        skip(300);
        refundOrder(a, alice, 2_000 * DOLLAR);
        assertNoLooserThanTheHub(1_000 * DOLLAR);
        skip(6_900);
        assertNoLooserThanTheHub(1_000 * DOLLAR);
    }

    /// As above, with a deposit after the cut and before the refund: the window no longer
    /// holds the rate that it drained at when the refunded deposit was new.
    function test_ARefundAfterALowerRateAndANewerDepositFreesNoMoreThanTheWindowCounts() public {
        uint64 a = deposit(alice, 2_000 * USDC, toTao(alice));
        skip(1_200);
        deposit(bob, 1_000 * USDC, toTao(bob));
        hubSettles(5_000 * DOLLAR, 1_000 * DOLLAR);
        setLimits(dollars(50_000, 2_000, 2_000, 2_000));
        skip(100);
        deposit(bob, 500 * USDC, toTao(bob));
        hubSettles(2_000 * DOLLAR, 500 * DOLLAR);
        skip(100);
        refundOrder(a, alice, 2_000 * DOLLAR);
        assertNoLooserThanTheHub(2_000 * DOLLAR);
        skip(1_800);
        assertNoLooserThanTheHub(2_000 * DOLLAR);
    }

    /// A refund of a deposit made before the window last emptied frees nothing: the refill
    /// gave all of it back already.
    function test_ARefundOfADepositFromBeforeTheWindowEmptiedFreesNothing() public {
        uint64 a = deposit(alice, 2_000 * USDC, toTao(alice));
        skip(2 hours);
        deposit(bob, 2_000 * USDC, toTao(bob));
        hubSettles(5_000 * DOLLAR, 2_000 * DOLLAR);
        // The rate fell so far that the refill since the old deposit seems small.
        setLimits(dollars(50_000, 2_000, 500, 2_000));
        refundOrder(a, alice, 2_000 * DOLLAR);
        assertNoLooserThanTheHub(500 * DOLLAR);
        skip(2 hours);
        assertNoLooserThanTheHub(500 * DOLLAR);
    }

    // ---------------------------------------------------------------- reserved

    function test_TheMessageOfWrappedGammaIsReservedAndRefused() public {
        // Kind 6: mint wrapped gamma of a subnet to an address.
        bytes memory reserved =
            abi.encode(Wire.KIND_MINT_GAMMA, hubNonce, LIUM, alice, uint64(5 * DOLLAR));
        vm.expectRevert(Portal.LockAndMintDisabled.selector);
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, reserved);
        assertFalse(portal.processed(hubNonce));
        // The place of the wrapped gamma tokens is kept, and holds nothing.
        assertEq(portal.wrappedGamma(LIUM), address(0));
    }
}

/// @notice A portal that holds no order slot refuses a deposit before it counts it.
contract PortalLimitsWithoutSlotsTest is Fixture {
    function initialOrderLimit() internal pure override returns (uint64) {
        return 1;
    }

    function startsWithWideLimits() internal pure override returns (bool) {
        return false;
    }

    function test_ADepositThatFindsNoSlotUsesNoRateAndNoEscrow() public {
        deposit(alice, 100 * USDC, toTao(alice));
        (, uint256 before) = portal.depositBounds(toTao(alice));
        assertEq(before, 0);

        stable.mint(alice, 100 * USDC);
        vm.startPrank(alice);
        stable.approve(address(vault), 100 * USDC);
        vm.expectRevert(Portal.NoOrderSlot.selector);
        vault.deposit(address(stable), 100 * USDC, toTao(alice), 0, type(uint64).max);
        vm.stopPrank();
        assertEq(portal.escrowed(), 100 * UNIT);

        // The hub grants a slot: the deposit that failed left no trace.
        mailbox.deliver(portal, HUB_DOMAIN, GATEWAY, orderLimitBody(hubNonce++, 2));
        (, uint256 room) = portal.depositBounds(toTao(alice));
        assertEq(room, 2_000 * UNIT);
    }
}
