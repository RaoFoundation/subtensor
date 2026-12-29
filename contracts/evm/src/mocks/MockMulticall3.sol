// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// @notice The one function of Multicall3 that a verifier of signatures uses, for local
/// networks: public networks have Multicall3 itself, at
/// 0xcA11bde05977b3631167028862bE2a173976CA11. A service asks, in one read-only call,
/// that a wallet's factory deploy the wallet and that the wallet say whether a signature
/// is its own (EIP-6492).
contract MockMulticall3 {
    struct Call3 {
        address target;
        bool allowFailure;
        bytes callData;
    }

    struct Result {
        bool success;
        bytes returnData;
    }

    error CallFailed(uint256 index);

    /// @notice Makes `calls` in order and returns what each answered. A call that fails
    /// reverts the whole, unless it is allowed to fail. It takes no coin: Multicall3
    /// does, and a read-only call sends none.
    function aggregate3(Call3[] calldata calls) external returns (Result[] memory results) {
        results = new Result[](calls.length);
        for (uint256 i = 0; i < calls.length; ++i) {
            (bool success, bytes memory returnData) = calls[i].target.call(calls[i].callData);
            // As Multicall3: one call that may not fail undoes all of them.
            // forge-lint: disable-next-line(require-revert-in-loop)
            if (!success && !calls[i].allowFailure) revert CallFailed(i);
            results[i] = Result(success, returnData);
        }
    }
}
