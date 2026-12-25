// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC20Permit} from "@openzeppelin/contracts/token/ERC20/extensions/ERC20Permit.sol";

/// @notice USDS for local networks and tests: 18 decimals, and anyone can mint. Never
/// deploy it where it could be mistaken for money.
contract MockUsds is ERC20Permit {
    constructor() ERC20("USDS Stablecoin (local)", "USDS") ERC20Permit("USDS Stablecoin (local)") {}

    function mint(address to, uint256 amount) external {
        _mint(to, amount);
    }
}
