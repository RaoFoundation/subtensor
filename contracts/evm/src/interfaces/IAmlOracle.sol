// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// @notice A list of addresses that the bridge must not serve, as Chainalysis' sanctions
/// oracle answers. The portal asks each oracle that its owner names.
interface IAmlOracle {
    function isSanctioned(address account) external view returns (bool);
}
