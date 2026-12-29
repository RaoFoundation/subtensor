// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Clones} from "@openzeppelin/contracts/proxy/Clones.sol";
import {Create2} from "@openzeppelin/contracts/utils/Create2.sol";

import {AlphaToken} from "./AlphaToken.sol";
import {BasketToken} from "./BasketToken.sol";
import {CanonicalTao} from "./CanonicalTao.sol";

/// @title Creates the canonical tokens for a portal.
/// @notice A library that is deployed once and linked into the portal. The portal runs
/// these functions as its own code (a delegate call), so the portal is the creator of each
/// token: the token takes the portal as its minter, and the token's address depends on
/// the portal and the subnet alone, as if the portal held this code itself.
///
/// It exists for one reason: a contract's code has a size limit, and the creation code
/// of the tokens is more than the portal has room for. The library keeps
/// no state and has no owner. Called directly, not through a portal, it does nothing: the
/// compiler has a library refuse a direct call that could change state.
library TokenDeployer {
    /// @notice The salt of canonical TAO. An alpha token's salt is its netuid, and a
    /// basket token's is its basket's id: the two have other creation code, so a subnet
    /// and a basket of the same number have tokens at other addresses.
    bytes32 private constant TAO_SALT = keccak256("TAO");

    /// @notice Creates canonical TAO, with the caller's label before its name and its
    /// symbol. Reverts if the caller has created it before.
    function createTao(string calldata namePrefix, string calldata symbolPrefix)
        external
        returns (CanonicalTao)
    {
        return new CanonicalTao{salt: TAO_SALT}(namePrefix, symbolPrefix);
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

    /// @notice Creates the code that every basket token runs: deployed once, by the
    /// portal, so that each token takes the portal as its minter. No basket uses it as a
    /// token itself.
    function createBasketCode() external returns (BasketToken) {
        return new BasketToken{salt: keccak256("BASKET")}();
    }

    /// @notice Creates the token of the validator basket `basket`: a minimal proxy
    /// (EIP-1167) of `code`, of 45 bytes, that keeps its own balances, name and symbol.
    /// Its salt is the basket's id. Reverts if the caller has created it before.
    function createBasket(BasketToken code, uint16 basket) external returns (BasketToken) {
        return BasketToken(Clones.cloneDeterministic(address(code), bytes32(uint256(basket))));
    }

    /// @notice The address of the token of the basket `basket` that the caller creates,
    /// whether it exists yet or not.
    function basketTokenAddress(BasketToken code, uint16 basket) external view returns (address) {
        return Clones.predictDeterministicAddress(address(code), bytes32(uint256(basket)));
    }
}
