// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC20Permit} from "@openzeppelin/contracts/token/ERC20/extensions/ERC20Permit.sol";

/// @notice A stablecoin for local networks and tests: six decimals, permits as USDC takes
/// them (EIP-2612), and anyone can mint. Never deploy it where it could be mistaken for
/// money.
contract MockStable is ERC20Permit {
    mapping(address account => bool) public blocked;

    error Blocked();

    constructor() ERC20("USD Coin (local)", "USDC") ERC20Permit("USD Coin (local)") {}

    function decimals() public pure override returns (uint8) {
        return 6;
    }

    function mint(address to, uint256 amount) external {
        _mint(to, amount);
    }

    /// @notice Blocks or unblocks an address, as an issuer's blocklist does. For tests of
    /// payments that the stablecoin refuses.
    function setBlocked(address account, bool isBlocked) external {
        blocked[account] = isBlocked;
    }

    function _update(address from, address to, uint256 value) internal override {
        if (blocked[from] || blocked[to]) revert Blocked();
        super._update(from, to, value);
    }
}
