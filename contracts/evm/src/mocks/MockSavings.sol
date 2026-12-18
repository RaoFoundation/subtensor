// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";

/// @notice sUSDS for test networks: an 18-decimal token whose value in USDS grows at a
/// fixed yearly rate. Only its minter (the mock PSM) mints and burns. Never deploy it
/// where it could be mistaken for money.
contract MockSavings is ERC20 {
    /// @notice What one token was worth in USDS at `start`, times 1e27.
    uint256 public constant START_RATE = 1e27;
    uint256 public immutable start;
    /// @notice The yearly growth, in parts of 1e18.
    uint256 public immutable yearly;
    address public minter;
    address public immutable deployer;

    error OnlyMinter();

    constructor(uint256 yearly_) ERC20("Savings USDS (test)", "sUSDS") {
        start = block.timestamp;
        yearly = yearly_;
        deployer = msg.sender;
    }

    /// @notice Names the minter once.
    function setMinter(address minter_) external {
        if (msg.sender != deployer || minter != address(0)) revert OnlyMinter();
        minter = minter_;
    }

    /// @notice What one token is worth in USDS now, times 1e27.
    function rate() public view returns (uint256) {
        return START_RATE + START_RATE * yearly * (block.timestamp - start) / 365 days / 1e18;
    }

    function mint(address to, uint256 amount) external {
        if (msg.sender != minter) revert OnlyMinter();
        _mint(to, amount);
    }

    function burn(address from, uint256 amount) external {
        if (msg.sender != minter) revert OnlyMinter();
        _burn(from, amount);
    }
}
