// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC20Permit} from "@openzeppelin/contracts/token/ERC20/extensions/ERC20Permit.sol";

import {IndexToken} from "./IndexToken.sol";
import {RailsToken} from "./RailsToken.sol";

/// @title Canonical TAO.
/// @notice One token is one share of the TAO that the hub stakes on Bittensor's root
/// network. The hub stakes it from one coldkey that has no key, at one hotkey of its own
/// that lends its stake weight to the leading validators of every subnet as their parent.
/// What the stake earns is staked again, so a token is worth more TAO over time: see
/// `IndexToken`. The live rate is on Bittensor (`RailsApi.tao_rate`).
contract CanonicalTao is IndexToken, ERC20Permit {
    /// @param namePrefix What the portal's label puts before the name. Empty at the
    /// canonical deployment: the token is then "Staked TAO".
    /// @param symbolPrefix What the label puts before the symbol. Empty at the canonical
    /// deployment: the token is then "sTAO". It is staked TAO, not wrapped TAO: a token is
    /// a share of the stake, and is worth more TAO as the stake earns.
    constructor(string memory namePrefix, string memory symbolPrefix)
        ERC20Permit(string.concat(namePrefix, "Staked TAO"))
    {
        _initialize(string.concat(namePrefix, "Staked TAO"), string.concat(symbolPrefix, "sTAO"));
    }

    function decimals() public pure override(ERC20, RailsToken) returns (uint8) {
        return RailsToken.decimals();
    }

    function name() public view override(ERC20, IndexToken) returns (string memory) {
        return IndexToken.name();
    }

    function symbol() public view override(ERC20, IndexToken) returns (string memory) {
        return IndexToken.symbol();
    }

    function _update(address from, address to, uint256 value) internal override(ERC20, IndexToken) {
        IndexToken._update(from, to, value);
    }
}
