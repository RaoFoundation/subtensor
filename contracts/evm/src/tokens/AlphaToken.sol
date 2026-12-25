// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IndexToken} from "./IndexToken.sol";

/// @title The alpha token of one subnet.
/// @notice One token is one share of the hub's vault for the subnet, which stakes alpha at
/// the subnet's index hotkey. The token is worth more alpha as the stake earns: see
/// `IndexToken`. The live rate is on Bittensor (the `RailsApi.alpha_rate` runtime API).
contract AlphaToken is IndexToken {
    /// @notice The subnet.
    uint16 public netuid;

    /// @notice Sets the subnet and the name once. Only the portal, when it creates the
    /// token.
    function initialize(uint16 netuid_, string calldata name_, string calldata symbol_)
        external
        onlyPortal
    {
        _initialize(name_, symbol_);
        netuid = netuid_;
    }
}
