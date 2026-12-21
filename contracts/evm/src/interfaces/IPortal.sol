// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Wire} from "../Wire.sol";

/// @notice What the vault and the canonical tokens call on the portal after they took a
/// payer's funds.
interface IPortal {
    /// @notice The vault locked `dollars`, with 9 decimals, for `payer`, paid in `coin`
    /// (its place in the vault's list plus one). Sends the order to the hub. Only the
    /// vault may call this.
    /// @return nonce The order's sequence number.
    function deposited(
        address payer,
        uint16 coin,
        uint64 dollars,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) external returns (uint64 nonce);

    /// @notice The calling canonical token burned `amount` of `payer`'s. Sends the order to
    /// the hub. Only a canonical token of this portal may call this.
    /// @return nonce The order's sequence number.
    function sold(
        address payer,
        uint64 amount,
        Wire.Destination calldata destination,
        uint64 minOut,
        uint64 deadline
    ) external returns (uint64 nonce);

    /// @notice What the portal owes in dollars with 9 decimals: what is in escrow for the
    /// hub, and what the hub told it to pay and the vault has not paid yet.
    function liabilities() external view returns (uint256);

    /// @notice The limits of the chain that the hub set last.
    function limits() external view returns (Wire.Limits memory);
}
