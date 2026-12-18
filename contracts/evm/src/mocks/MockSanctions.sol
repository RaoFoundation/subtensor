// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IAmlOracle} from "../interfaces/IAmlOracle.sol";

/// @notice An AML list for test networks, with Chainalysis' interface: its owner lists
/// and unlists addresses, and can make it fail, as an oracle that cannot answer.
contract MockSanctions is IAmlOracle {
    address public immutable owner;
    bool public broken;
    mapping(address account => bool) public listed;

    event Listed(address indexed account, bool listed);

    error OnlyOwner();
    error OracleDown();

    constructor() {
        owner = msg.sender;
    }

    function setListed(address account, bool isListed) external {
        if (msg.sender != owner) revert OnlyOwner();
        listed[account] = isListed;
        emit Listed(account, isListed);
    }

    function setBroken(bool isBroken) external {
        if (msg.sender != owner) revert OnlyOwner();
        broken = isBroken;
    }

    function isSanctioned(address account) external view returns (bool) {
        if (broken) revert OracleDown();
        return listed[account];
    }
}
