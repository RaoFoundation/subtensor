// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC20Permit} from "@openzeppelin/contracts/token/ERC20/extensions/ERC20Permit.sol";

import {RailsToken} from "./RailsToken.sol";

/// @title Canonical TAO.
/// @notice One token is one TAO that the hub holds in its reserve on Bittensor.
contract CanonicalTao is RailsToken, ERC20Permit {
    /// @param namePrefix What the portal's label puts before the name. Empty at the
    /// canonical deployment: the token is then "Bittensor".
    /// @param symbolPrefix What the label puts before the symbol. Empty at the canonical
    /// deployment: the token is then "TAO".
    constructor(string memory namePrefix, string memory symbolPrefix)
        ERC20(string.concat(namePrefix, "Bittensor"), string.concat(symbolPrefix, "TAO"))
        ERC20Permit(string.concat(namePrefix, "Bittensor"))
    {}

    function decimals() public pure override(ERC20, RailsToken) returns (uint8) {
        return RailsToken.decimals();
    }

    /// @notice Mints `amount` to `to`. Only the portal, on a credit from the hub.
    function mint(address to, uint256 amount) external onlyPortal {
        _mint(to, amount);
    }
}
