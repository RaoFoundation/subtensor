// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Test} from "forge-std/Test.sol";

import {RateLimit} from "../src/RateLimit.sol";

contract RateLimitHarness {
    using RateLimit for RateLimit.Window;

    RateLimit.Window public window;

    function retarget(uint128 limit, uint64 period) external {
        window.retarget(limit, period);
    }

    function consume(uint256 amount) external {
        window.consume(amount);
    }

    function consumeUnder(uint128 limit, uint64 period, uint256 amount) external {
        window.consumeUnder(limit, period, amount);
    }

    function restore(uint256 amount) external {
        window.restoreUnder(window.limit, window.period, amount, block.timestamp);
    }

    function restoreUnder(uint128 limit, uint64 period, uint256 amount, uint256 since) external {
        window.restoreUnder(limit, period, amount, since);
    }

    function available() external view returns (uint256) {
        return window.availableAt(block.timestamp);
    }

    function availableUnder(uint128 limit, uint64 period) external view returns (uint256) {
        return window.availableUnder(limit, period, block.timestamp);
    }
}

contract RateLimitTest is Test {
    RateLimitHarness internal limiter = new RateLimitHarness();

    function setUp() public {
        vm.warp(1_800_000_000);
        limiter.retarget(1_000, 100);
    }

    function test_AFullWindowGivesTheLimitAtOnce() public {
        assertEq(limiter.available(), 1_000);
        limiter.consume(1_000);
        assertEq(limiter.available(), 0);
        vm.expectRevert(abi.encodeWithSelector(RateLimit.RateLimited.selector, 1, 0));
        limiter.consume(1);
    }

    function test_WhatWasUsedRefillsEvenlyOverThePeriod() public {
        limiter.consume(1_000);
        skip(25);
        assertEq(limiter.available(), 250);
        limiter.consume(250);
        skip(50);
        assertEq(limiter.available(), 500);
        skip(1_000);
        assertEq(limiter.available(), 1_000);
    }

    function test_ALimitOfZeroAllowsNothing() public {
        limiter.retarget(0, 100);
        assertEq(limiter.available(), 0);
        limiter.consume(0);
        vm.expectRevert(abi.encodeWithSelector(RateLimit.RateLimited.selector, 1, 0));
        limiter.consume(1);
    }

    function test_APeriodOfZeroRefillsAtOnce() public {
        limiter.retarget(1_000, 0);
        limiter.consume(1_000);
        assertEq(limiter.available(), 1_000);
        vm.expectRevert(abi.encodeWithSelector(RateLimit.RateLimited.selector, 1_001, 1_000));
        limiter.consume(1_001);
    }

    function test_RetargetingKeepsWhatIsInUse() public {
        limiter.consume(800);
        limiter.retarget(500, 100);
        // More is in use than the new limit allows: nothing is available until it refills.
        assertEq(limiter.available(), 0);
        skip(60);
        assertEq(limiter.available(), 0);
        skip(10);
        assertEq(limiter.available(), 50);
    }

    function test_AWindowAboveItsLimitTakesMoreThanAPeriodToEmpty() public {
        limiter.consume(1_000);
        limiter.retarget(200, 100);
        skip(100);
        // One period gave back 200 of the 1,000.
        assertEq(limiter.available(), 0);
        skip(300);
        assertEq(limiter.available(), 0);
        skip(50);
        assertEq(limiter.available(), 100);
        skip(50);
        assertEq(limiter.available(), 200);
    }

    // ---------------------------------------------------------------- terms kept elsewhere

    /// The same numbers as the hub's test of `RateWindow::under_new_terms`
    /// (`common/src/rails.rs`): the two must agree.
    function test_NewTermsGiveBackAtTheSlowerRate() public {
        limiter.consume(800);

        // The terms fell to 500. The window gives back five a second from its last use
        // on, not ten.
        assertEq(limiter.availableUnder(500, 100), 0);
        skip(60);
        assertEq(limiter.availableUnder(500, 100), 0);
        skip(40);
        assertEq(limiter.availableUnder(500, 100), 200);
    }

    function test_HigherTermsHoldAtOnceAndGiveBackAtTheOldRate() public {
        limiter.consume(800);
        skip(10);
        // 700 are still in use at the old rate; at the new one it would be 300.
        assertEq(limiter.availableUnder(5_000, 100), 4_300);
        limiter.consumeUnder(5_000, 100, 4_300);
        assertEq(limiter.availableUnder(5_000, 100), 0);
        (uint128 limit, uint128 used,,,,) = limiter.window();
        assertEq(limit, 5_000);
        assertEq(used, 5_000);
    }

    function test_TheSameTermsChangeNothingAndAnUnusedWindowIsFull() public {
        limiter.consume(800);
        skip(30);
        assertEq(limiter.availableUnder(1_000, 100), limiter.available());
        RateLimitHarness unused = new RateLimitHarness();
        assertEq(unused.availableUnder(300, 100), 300);
        unused.consumeUnder(300, 100, 300);
        vm.expectRevert(abi.encodeWithSelector(RateLimit.RateLimited.selector, 1, 0));
        unused.consumeUnder(300, 100, 1);
    }

    function test_WhatIsGivenBackCanBeUsedAgainAndNoMoreThanWasInUse() public {
        limiter.consume(900);
        limiter.restore(400);
        assertEq(limiter.available(), 500);
        // More than is in use: the window is full, not above full.
        limiter.restore(5_000);
        assertEq(limiter.available(), 1_000);
        limiter.restore(1);
        assertEq(limiter.available(), 1_000);
    }

    function test_ALateRefundFreesOnlyWhatTheWindowStillCounts() public {
        uint256 start = block.timestamp;
        limiter.consume(1_000);
        // A period later the window is full again, and newer use takes it all.
        skip(100);
        limiter.consume(1_000);
        // The refund of the first use frees nothing: the refill gave it back already.
        limiter.restoreUnder(1_000, 100, 1_000, start);
        assertEq(limiter.available(), 0);
        // Half a period after its use, half of it is still counted.
        uint256 half = block.timestamp;
        skip(100);
        limiter.consume(1_000);
        skip(50);
        limiter.restoreUnder(1_000, 100, 1_000, half + 100);
        assertEq(limiter.available(), 1_000);
        // Under a lower limit, the refill is the slower one: of 1,000 used half a period
        // ago, 900 is still counted, and all of it comes back.
        RateLimitHarness lowered = new RateLimitHarness();
        lowered.consumeUnder(1_000, 100, 1_000);
        uint256 at = block.timestamp;
        skip(50);
        lowered.restoreUnder(200, 100, 1_000, at);
        assertEq(lowered.availableUnder(200, 100), 200);
    }

    /// Under terms that change at any time, no span of one period lets through more than
    /// the highest limit of the span once over, on top of what the window held.
    function testFuzz_ChangingTermsNeverAdmitMoreThanTheHighestRate(
        uint64[8] memory limits,
        uint256[8] memory amounts,
        uint16[8] memory waits
    ) public {
        uint256 highest;
        uint256 total;
        uint256 start = vm.getBlockTimestamp();
        RateLimitHarness window = new RateLimitHarness();
        for (uint256 i = 0; i < limits.length; ++i) {
            uint128 limit = uint128(bound(limits[i], 0, 1e18));
            if (limit > highest) highest = limit;
            skip(bound(waits[i], 0, 30));
            uint256 available = window.availableUnder(limit, 100);
            assertLe(available, limit);
            uint256 amount = bound(amounts[i], 0, available);
            window.consumeUnder(limit, 100, amount);
            total += amount;
            uint256 refilled = highest * (vm.getBlockTimestamp() - start) / 100;
            assertLe(total, highest + refilled + 1);
            uint256 over = window.availableUnder(limit, 100) + 1;
            vm.expectRevert(abi.encodeWithSelector(RateLimit.RateLimited.selector, over, over - 1));
            window.consumeUnder(limit, 100, over);
        }
    }

    /// Whatever the uses and the waits, no span of one period lets more than twice the
    /// limit through, and no single moment lets more than the limit.
    function testFuzz_UseNeverExceedsTheLimitPlusTheRefill(
        uint128 limit,
        uint64 period,
        uint256[8] memory amounts,
        uint32[8] memory waits
    ) public {
        limit = uint128(bound(limit, 1, type(uint96).max));
        period = uint64(bound(period, 1, 365 days));
        limiter.retarget(limit, period);
        uint256 start = vm.getBlockTimestamp();
        uint256 total;
        for (uint256 i = 0; i < amounts.length; ++i) {
            skip(bound(waits[i], 0, period / 4));
            uint256 available = limiter.available();
            assertLe(available, limit);
            uint256 amount = bound(amounts[i], 0, available);
            limiter.consume(amount);
            total += amount;
            // What passed is at most a full window plus what refilled since the start.
            uint256 refilled = uint256(limit) * (vm.getBlockTimestamp() - start) / period;
            assertLe(total, uint256(limit) + refilled + 1);
            // One more than what is left never passes.
            uint256 over = limiter.available() + 1;
            vm.expectRevert(abi.encodeWithSelector(RateLimit.RateLimited.selector, over, over - 1));
            limiter.consume(over);
        }
    }

    /// A window that counted a use and gives it back later, whatever the terms did in
    /// between, never admits more than a window that never counted it: the hub's, which
    /// never counts a deposit that it refunds.
    function testFuzz_ARefundNeverFreesMoreThanTheUseStillHolds(
        uint64 first,
        uint64[8] memory limits,
        uint256[8] memory amounts,
        uint16[8] memory waits,
        uint8 refundAt
    ) public {
        RateLimitHarness portal = new RateLimitHarness();
        RateLimitHarness hub = new RateLimitHarness();
        uint256 start = vm.getBlockTimestamp();
        uint256 use = bound(first, 0, 1e18);
        portal.consumeUnder(uint128(use), 100, use);
        uint256 refund = bound(refundAt, 0, limits.length - 1);
        for (uint256 i = 0; i < limits.length; ++i) {
            uint128 limit = uint128(bound(limits[i], 0, 1e18));
            skip(bound(waits[i], 0, 60));
            uint256 room = portal.availableUnder(limit, 100);
            uint256 hubRoom = hub.availableUnder(limit, 100);
            if (hubRoom < room) room = hubRoom;
            uint256 amount = bound(amounts[i], 0, room);
            portal.consumeUnder(limit, 100, amount);
            hub.consumeUnder(limit, 100, amount);
            if (i == refund) portal.restoreUnder(limit, 100, use, start);
            assertLe(portal.availableUnder(limit, 100), hub.availableUnder(limit, 100));
        }
    }
}
