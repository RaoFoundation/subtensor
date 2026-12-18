// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

/// @notice The minting of a token whose wards may mint, as Sky's USDS has it.
interface IWardMintable {
    function mint(address to, uint256 amount) external;
}

/// @title A faucet of a test deployment's USDS.
/// @notice Gives anyone `amount` of the token, at most once in `cooldown` seconds per
/// address. The token's owner makes the faucet a ward (`rely`) so that it may mint. Test
/// networks only: the token it mints has no value.
contract UsdsFaucet {
    IWardMintable public immutable token;
    /// @notice What one drip gives, in the token's units.
    uint256 public immutable amount;
    /// @notice How long an address waits between drips, in seconds.
    uint256 public immutable cooldown;
    /// @notice When each address may drip again, in Unix seconds.
    mapping(address account => uint256) public nextDrip;

    event Dripped(address indexed to, uint256 amount);

    error TooSoon(uint256 next);

    constructor(IWardMintable token_, uint256 amount_, uint256 cooldown_) {
        token = token_;
        amount = amount_;
        cooldown = cooldown_;
    }

    /// @notice Mints `amount` to the caller.
    function drip() external {
        uint256 next = nextDrip[msg.sender];
        if (block.timestamp < next) revert TooSoon(next);
        nextDrip[msg.sender] = block.timestamp + cooldown;
        emit Dripped(msg.sender, amount);
        token.mint(msg.sender, amount);
    }
}
