// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {BitMaps} from "@openzeppelin/contracts/utils/structs/BitMaps.sol";

import {Wire} from "../Wire.sol";
import {AlphaToken} from "./AlphaToken.sol";
import {BasketToken} from "./BasketToken.sol";
import {TokenDeployer} from "./TokenDeployer.sol";

/// @title The portal's handling of the hub's messages about its tokens.
/// @notice A library that is deployed once and linked into the portal, as
/// `TokenDeployer` is. The portal runs it as its own code (a delegate call) on the
/// portal's own storage, which it passes in: the messages that create an alpha token or
/// a basket token, and the one that renames an alpha token. Its events and errors are
/// the portal's, and they come from the portal's address. It exists to keep the
/// portal's code under the size limit; it keeps no state of its own.
library TokenRegistry {
    using BitMaps for BitMaps.BitMap;

    event TokenCreated(uint16 indexed netuid, address token, string name, string symbol);
    event TokenRenamed(uint16 indexed netuid, string name);
    event BasketTokenCreated(uint16 indexed basket, address token, string name, string symbol);
    event RegistryMismatch(uint16 indexed netuid, address listed, address token);

    error AlreadyProcessed(uint64 nonce);
    error NoSuchToken(uint16 netuid);
    error TokenExists(uint16 netuid);
    error BasketExists(uint16 basket);

    /// @dev The transport delivers a message once, as the portal's own check.
    function _markProcessed(BitMaps.BitMap storage processed, uint64 nonce) private {
        if (processed.get(nonce)) revert AlreadyProcessed(nonce);
        processed.set(nonce);
    }

    /// @notice Creates the alpha token that the hub's message `body` registers.
    function registerAlpha(
        bytes calldata body,
        BitMaps.BitMap storage processed,
        mapping(uint16 => AlphaToken) storage tokens,
        mapping(address => uint256) storage netuidPlusOne,
        string storage labelName
    ) external {
        Wire.RegisterToken memory register = Wire.decodeRegisterToken(body);
        _markProcessed(processed, register.nonce);
        if (address(tokens[register.netuid]) != address(0)) revert TokenExists(register.netuid);
        // The library is the portal's own code. It creates the token, and the token's
        // constructor calls nothing.
        // forge-lint: disable-next-line(reentrancy-no-eth)
        AlphaToken token = TokenDeployer.createAlpha(register.netuid);
        tokens[register.netuid] = token;
        netuidPlusOne[address(token)] = uint256(register.netuid) + 1;
        // An alpha token keeps the subnet's own symbol: the label marks its name only.
        register.name = string.concat(labelName, register.name);
        emit TokenCreated(register.netuid, address(token), register.name, register.symbol);
        // The token is where the portal creates it, whatever the hub lists. A difference
        // is a mistake in the hub's registry, which its admin corrects there.
        if (register.token != address(token)) {
            emit RegistryMismatch(register.netuid, register.token, address(token));
        }
        token.initialize(register.netuid, register.name, register.symbol);
    }

    /// @notice Renames the alpha token that the hub's message `body` names. The hub's
    /// messages can arrive in another order than it made them: a token keeps the name of
    /// the newest message. A name for a token that does not exist yet fails, and the
    /// transport delivers it again after the token's creation.
    function rename(
        bytes calldata body,
        BitMaps.BitMap storage processed,
        mapping(uint16 => AlphaToken) storage tokens,
        mapping(uint16 => uint64) storage nameNonce,
        string storage labelName
    ) external {
        (uint64 nonce, uint16 netuid, string memory name) = Wire.decodeRenameToken(body);
        _markProcessed(processed, nonce);
        AlphaToken token = tokens[netuid];
        if (address(token) == address(0)) revert NoSuchToken(netuid);
        if (nonce < nameNonce[netuid]) return;
        nameNonce[netuid] = nonce;
        name = string.concat(labelName, name);
        emit TokenRenamed(netuid, name);
        token.rename(name);
    }

    /// @notice As `registerAlpha`, for the token of a validator basket: the message's
    /// netuid carries the basket's id, and the label marks the name and the symbol.
    function registerBasket(
        bytes calldata body,
        BitMaps.BitMap storage processed,
        mapping(uint16 => BasketToken) storage tokens,
        mapping(address => uint256) storage basketPlusOne,
        BasketToken code,
        string storage labelName,
        string storage labelSymbol
    ) external {
        Wire.RegisterToken memory register = Wire.decodeRegisterToken(body);
        _markProcessed(processed, register.nonce);
        uint16 basket = register.netuid;
        if (address(tokens[basket]) != address(0)) revert BasketExists(basket);
        // forge-lint: disable-next-line(reentrancy-no-eth)
        BasketToken token = TokenDeployer.createBasket(code, basket);
        tokens[basket] = token;
        basketPlusOne[address(token)] = uint256(basket) + 1;
        register.name = string.concat(labelName, register.name);
        register.symbol = string.concat(labelSymbol, register.symbol);
        emit BasketTokenCreated(basket, address(token), register.name, register.symbol);
        if (register.token != address(token)) {
            emit RegistryMismatch(basket, register.token, address(token));
        }
        token.initialize(basket, register.name, register.symbol);
    }
}
