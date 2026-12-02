// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Create2} from "@openzeppelin/contracts/utils/Create2.sol";

import {AlphaToken} from "./AlphaToken.sol";
import {CanonicalTao} from "./CanonicalTao.sol";

/// @title Creates the canonical tokens for a portal.
/// @notice A library that is deployed once and linked into the portal. The portal runs
/// these functions as its own code (a delegate call), so the portal is the creator of each
/// token: the token takes the portal as its minter, and the token's address depends on
/// the portal and the subnet alone, as if the portal held this code itself.
///
/// It exists for one reason: a contract's code has a size limit, and the creation code
/// of the two tokens is two fifths of what the portal would be with it. The library keeps
/// no state and has no owner. Called directly, not through a portal, it does nothing: the
/// compiler has a library refuse a direct call that could change state.
library TokenDeployer {
    /// @notice The salt of canonical TAO. An alpha token's salt is its netuid.
    bytes32 private constant TAO_SALT = keccak256("TAO");

    /// @notice Creates canonical TAO. Reverts if the caller has created it before.
    function createTao() external returns (CanonicalTao) {
        return new CanonicalTao{salt: TAO_SALT}();
    }

    /// @notice Creates the alpha token of `netuid`. Reverts if the caller has created it
    /// before.
    function createAlpha(uint16 netuid) external returns (AlphaToken) {
        return new AlphaToken{salt: bytes32(uint256(netuid))}();
    }

    /// @notice The address of the alpha token of `netuid` that the caller creates,
    /// whether it exists yet or not.
    function alphaTokenAddress(uint16 netuid) external view returns (address) {
        return
            Create2.computeAddress(
                bytes32(uint256(netuid)), keccak256(type(AlphaToken).creationCode)
            );
    }
}
