// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";
import {MessageHashUtils} from "@openzeppelin/contracts/utils/cryptography/MessageHashUtils.sol";

/// @title The security module that verifies the hub's messages to one portal.
/// @notice A multisig of the hub's bridge validators, as Hyperlane's message-id multisig
/// module verifies: the threshold of the validators signed the checkpoint of the message
/// (the origin, the hub's merkle tree, its root and index, and the message's id), and the
/// signatures come in the order of the validators.
///
/// The set is not fixed. The hub changes it with a message that the set before the
/// change signs; the portal hands that message's set here (`setValidators`). Messages
/// arrive in any order, so this module keeps every set with the first message nonce that
/// it signs: a message is verified against the set that was in force when the hub queued
/// it. The set that the hub changed from still verifies the messages that it signed.
///
/// Only the portal changes the set, and only on a message that this module verified. The
/// first set is given when the module is deployed. Not upgradeable.
contract RailsIsm {
    /// @notice Hyperlane's type of a message-id multisig module.
    uint8 public constant MESSAGE_ID_MULTISIG = 5;

    struct ValidatorSet {
        /// @notice The first nonce of a message to the portal that this set signs.
        uint64 fromNonce;
        uint32 epoch;
        uint32 threshold;
        address[] validators;
    }

    /// @notice The portal: the only caller of `setValidators`.
    address public immutable portal;
    /// @notice The sets, the oldest first.
    ValidatorSet[] private _sets;

    event ValidatorsSet(uint64 fromNonce, uint32 epoch, uint32 threshold, address[] validators);

    error OnlyPortal();
    error InvalidThreshold();
    error StaleSet(uint64 fromNonce);
    error NotEnoughSignatures(uint256 given, uint256 threshold);
    error InvalidSignature();
    error NoSet(uint64 nonce);

    constructor(address portal_, uint32 epoch, uint32 threshold, address[] memory validators) {
        portal = portal_;
        _push(0, epoch, threshold, validators);
    }

    /// @notice Hyperlane asks what kind of module this is.
    function moduleType() external pure returns (uint8) {
        return MESSAGE_ID_MULTISIG;
    }

    /// @notice Puts a new set in force for the messages from `fromNonce` on. Only the
    /// portal, on the hub's message of nonce `fromNonce - 1`, which the set before signed.
    function setValidators(
        uint64 fromNonce,
        uint32 epoch,
        uint32 threshold,
        address[] calldata validators
    ) external {
        if (msg.sender != portal) revert OnlyPortal();
        _push(fromNonce, epoch, threshold, validators);
    }

    function _push(uint64 fromNonce, uint32 epoch, uint32 threshold, address[] memory validators)
        private
    {
        if (threshold == 0 || threshold > validators.length) revert InvalidThreshold();
        uint256 count = _sets.length;
        if (count != 0 && fromNonce <= _sets[count - 1].fromNonce) revert StaleSet(fromNonce);
        _sets.push(
            ValidatorSet({
                fromNonce: fromNonce, epoch: epoch, threshold: threshold, validators: validators
            })
        );
        emit ValidatorsSet(fromNonce, epoch, threshold, validators);
    }

    /// @notice The set that signs the message of nonce `nonce` to the portal.
    function validatorsFor(uint64 nonce) public view returns (ValidatorSet memory) {
        for (uint256 index = _sets.length; index > 0; index--) {
            if (_sets[index - 1].fromNonce <= nonce) return _sets[index - 1];
        }
        revert NoSet(nonce);
    }

    /// @notice The set in force for the newest messages.
    function current() external view returns (ValidatorSet memory) {
        return _sets[_sets.length - 1];
    }

    /// @notice Verifies `message` with `metadata`: the merkle tree hook (32 bytes), the
    /// root (32), the index (4), and the signatures, 65 bytes each, in the order of the
    /// validators.
    function verify(bytes calldata metadata, bytes calldata message) external view returns (bool) {
        // Hyperlane's message: version (1), nonce (4), origin (4), sender (32),
        // destination (4), recipient (32), body.
        ValidatorSet memory set = validatorsFor(uint32(bytes4(message[1:5])));
        bytes32 digest = _digest(metadata, message);
        uint256 given = (metadata.length - 68) / 65;
        if (given < set.threshold) revert NotEnoughSignatures(given, set.threshold);
        uint256 next;
        for (uint256 i = 0; i < set.threshold; i++) {
            address signer = _signer(digest, metadata, 68 + i * 65);
            // The signatures follow the order of the validators: each is of one after
            // the last.
            while (next < set.validators.length && set.validators[next] != signer) {
                next++;
            }
            if (next == set.validators.length) revert InvalidSignature();
            next++;
        }
        return true;
    }

    /// @dev The digest that the validators sign: Hyperlane's checkpoint of the message.
    function _digest(bytes calldata metadata, bytes calldata message)
        private
        pure
        returns (bytes32)
    {
        uint32 origin = uint32(bytes4(message[5:9]));
        bytes32 domainHash =
            keccak256(abi.encodePacked(origin, bytes32(metadata[0:32]), "HYPERLANE"));
        return MessageHashUtils.toEthSignedMessageHash(
            keccak256(
                abi.encodePacked(
                    domainHash,
                    bytes32(metadata[32:64]),
                    uint32(bytes4(metadata[64:68])),
                    keccak256(message)
                )
            )
        );
    }

    function _signer(bytes32 digest, bytes calldata metadata, uint256 at)
        private
        pure
        returns (address signer)
    {
        ECDSA.RecoverError error;
        (signer, error,) = ECDSA.tryRecover(digest, metadata[at:at + 65]);
        if (error != ECDSA.RecoverError.NoError) revert InvalidSignature();
    }
}
