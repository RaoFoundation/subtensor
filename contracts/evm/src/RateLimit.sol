// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";

/// @title A linearly refilling allowance.
/// @notice At most `limit` can be used at once, and what was used is given back evenly over
/// `period` seconds: an empty window is full again after `period`. The hub runs the same
/// algorithm over blocks (`RateWindow` in the subtensor repository).
library RateLimit {
    /// @param peak For a window whose terms change (`consumeUnder`): the highest limit
    /// that it held since `emptiedAt`, before the one it holds now. No part of that time
    /// gave back faster than the higher of the two.
    /// @param emptiedAt When `consumeUnder` or `restoreUnder` last found nothing in use.
    struct Window {
        uint128 limit;
        uint128 used;
        uint64 period;
        uint64 updatedAt;
        uint64 peak;
        uint64 emptiedAt;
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
    /// (`RateWindow::under_new_terms`). External, so that its code is not in each
    /// contract that uses it.
    function consumeUnder(Window storage window, uint128 limit, uint64 period, uint256 amount)
        external
    {
        uint256 used = _usedUnder(window, limit, period, block.timestamp);
        uint256 available = limit > used ? limit - used : 0;
        if (amount > available) revert RateLimited(amount, available);
        _setTerms(window, limit, period, used);
        window.used = SafeCast.toUint128(used + amount);
    }

    /// @notice Gives back `amount` that `consumeUnder` counted at time `since` and that did
    /// not count after all, under `limit` and `period`, which may have changed since. Only
    /// what of it the window may still count: the refill since `since` has given some or
    /// all of it back already. Since the last use the window gave back at the slower of
    /// its limit and `limit`. Before, from `since` on, no part of the time gave back faster
    /// than the highest limit that the window held since it was last empty, and that rate
    /// is taken. If the window was empty after `since`, nothing of it is left. So a late
    /// refund does not free what newer use took, and the window never holds less than it
    /// should. External, as `consumeUnder`.
    function restoreUnder(
        Window storage window,
        uint128 limit,
        uint64 period,
        uint256 amount,
        uint256 since
    ) external {
        uint256 back = 0;
        if (since >= window.emptiedAt && period != 0) {
            uint256 last = since > window.updatedAt ? since : window.updatedAt;
            uint256 fastest = window.peak > window.limit ? window.peak : window.limit;
            uint256 slower = limit < window.limit ? limit : window.limit;
            uint256 refilled =
                (fastest * (last - since) + slower * (block.timestamp - last)) / period;
            back = amount > refilled ? amount - refilled : 0;
        }
        uint256 used = _usedUnder(window, limit, period, block.timestamp);
        _setTerms(window, limit, period, used);
        window.used = SafeCast.toUint128(used > back ? used - back : 0);
    }

    /// @dev Stores `limit` and `period` from now on, for a window that holds `used` now:
    /// the limit that it held joins `peak`, and a window that holds nothing starts afresh.
    function _setTerms(Window storage window, uint128 limit, uint64 period, uint256 used) private {
        if (used == 0) {
            window.peak = 0;
            window.emptiedAt = SafeCast.toUint64(block.timestamp);
        } else if (window.limit > window.peak) {
            window.peak = SafeCast.toUint64(window.limit);
        }
        window.limit = limit;
        window.period = period;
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
