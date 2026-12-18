// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IndexToken} from "./IndexToken.sol";

/// @title The token of one validator basket.
/// @notice One token is one share of a basket of the hub: TAO staked on Bittensor's root
/// network at a weighted set of validators. The stake earns, and the token is worth more
/// TAO over time: see `IndexToken`. A holder sells the token for TAO, for tUSD on
/// Bittensor or for the stablecoin. The live rate is on Bittensor (`RailsApi.basket_rate`).
contract BasketToken is IndexToken {
    /// @notice The basket's id on the hub.
    uint16 public basket;

    /// @notice Sets the basket and the name once. Only the portal, when it creates the
    /// token.
    function initialize(uint16 basket_, string calldata name_, string calldata symbol_)
        external
        onlyPortal
    {
        _initialize(name_, symbol_);
        basket = basket_;
    }
}
