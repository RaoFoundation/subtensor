// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// @notice The part of the Hyperlane Mailbox that the rails use.
interface IMailbox {
    /// @notice Sends `messageBody` to `recipientAddress` on `destinationDomain` through
    /// `hook`, the hook that runs after the Mailbox's required one. The zero address
    /// selects the Mailbox's default hook. `msg.value` pays the hooks.
    /// @param hookMetadata What the hooks read. Empty selects their defaults.
    function dispatch(
        uint32 destinationDomain,
        bytes32 recipientAddress,
        bytes calldata messageBody,
        bytes calldata hookMetadata,
        address hook
    ) external payable returns (bytes32 messageId);

    /// @notice What `dispatch` of the same message through the same hook costs.
    function quoteDispatch(
        uint32 destinationDomain,
        bytes32 recipientAddress,
        bytes calldata messageBody,
        bytes calldata hookMetadata,
        address hook
    ) external view returns (uint256 fee);

    function localDomain() external view returns (uint32);
}
