// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";

/// @title A linearly refilling allowance.
/// @notice At most `limit` can be used at once, and what was used is given back evenly over
/// `period` seconds: an empty window is full again after `period`. The hub runs the same
/// algorithm over blocks (`RateWindow` in the subtensor repository).
library RateLimit {
    struct Window {
        uint128 limit;
        uint128 used;
        uint64 period;
        uint64 updatedAt;
    }

    error RateLimited(uint256 amount, uint256 available);

    /// @notice What is in use at time `time`, after the refill since the last use. The
    /// refill is `limit` a period, also for a window that holds more than its limit
    /// because the limit was lowered: such a window takes more than one period to empty.
    function usedAt(Window memory window, uint256 time) internal pure returns (uint256) {
        if (window.period == 0) return 0;
        uint256 refilled = uint256(window.limit) * (time - window.updatedAt) / window.period;
        return window.used > refilled ? window.used - refilled : 0;
    }

    /// @notice What can be used at time `time`.
    function availableAt(Window memory window, uint256 time) internal pure returns (uint256) {
        uint256 used = usedAt(window, time);
        return window.limit > used ? window.limit - used : 0;
    }

    /// @notice Uses `amount` now, or reverts if the window does not have it.
    function consume(Window storage window, uint256 amount) internal {
        Window memory current = window;
        uint256 used = usedAt(current, block.timestamp);
        uint256 available = current.limit > used ? current.limit - used : 0;
        if (amount > available) revert RateLimited(amount, available);
        window.used = SafeCast.toUint128(used + amount);
        window.updatedAt = SafeCast.toUint64(block.timestamp);
    }

    /// @notice What can be used at time `time` under `limit` and `period`, which may have
    /// changed since the window was last used. See `consumeUnder`.
    function availableUnder(Window memory window, uint128 limit, uint64 period, uint256 time)
        internal
        pure
        returns (uint256)
    {
        uint256 used = _usedUnder(window, limit, period, time);
        return limit > used ? limit - used : 0;
    }

    /// @notice Uses `amount` now under `limit` and `period`, or reverts if the window does
    /// not have it. For a window whose terms someone else keeps, and that learns of a
    /// change only when it is used: what was in use is given back at the slower of the
    /// two rates for the whole time since the last use. So the window never admits more
    /// than the old terms or the new ones allow, whenever the change was, and a lower
    /// limit holds from the moment it is set. The hub's windows do the same
    /// (`RateWindow::under_new_terms`).
    function consumeUnder(Window storage window, uint128 limit, uint64 period, uint256 amount)
        internal
    {
        uint256 used = _usedUnder(window, limit, period, block.timestamp);
        uint256 available = limit > used ? limit - used : 0;
        if (amount > available) revert RateLimited(amount, available);
        window.limit = limit;
        window.period = period;
        window.used = SafeCast.toUint128(used + amount);
        window.updatedAt = SafeCast.toUint64(block.timestamp);
    }

    /// @notice Gives back `amount` that the window counted at time `since` and that did
    /// not count after all, under `limit` and `period`, which may have changed since. Only
    /// what of it the window still counts: the refill since `since`, at the slower of the
    /// old and the new rates, has given some or all of it back already. So a late refund
    /// does not free what newer use took, and the window never holds less than it should.
    function restoreUnder(
        Window storage window,
        uint128 limit,
        uint64 period,
        uint256 amount,
        uint256 since
    ) internal {
        uint256 used = _usedUnder(window, limit, period, block.timestamp);
        uint256 rate = limit < window.limit ? limit : window.limit;
        uint256 refilled = period == 0 ? amount : rate * (block.timestamp - since) / period;
        uint256 back = amount > refilled ? amount - refilled : 0;
        window.limit = limit;
        window.period = period;
        window.used = SafeCast.toUint128(used > back ? used - back : 0);
        window.updatedAt = SafeCast.toUint64(block.timestamp);
    }

    function _usedUnder(Window memory window, uint128 limit, uint64 period, uint256 time)
        private
        pure
        returns (uint256 used)
    {
        used = usedAt(window, time);
        window.limit = limit;
        window.period = period;
        uint256 slowly = usedAt(window, time);
        if (slowly > used) used = slowly;
    }

    /// @notice Sets the limit and the period. What is in use now stays in use.
    function retarget(Window storage window, uint128 limit, uint64 period) internal {
        uint256 used = usedAt(window, block.timestamp);
        window.limit = limit;
        window.period = period;
        window.used = SafeCast.toUint128(used);
        window.updatedAt = SafeCast.toUint64(block.timestamp);
    }
}
