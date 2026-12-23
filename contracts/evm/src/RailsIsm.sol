// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {
    IInterchainSecurityModule
} from "../vendor/hyperlane/interfaces/IInterchainSecurityModule.sol";
import {
    AbstractMessageIdMultisigIsm
} from "../vendor/hyperlane/isms/multisig/AbstractMessageIdMultisigIsm.sol";
import {AbstractMultisigIsm} from "../vendor/hyperlane/isms/multisig/AbstractMultisigIsm.sol";
import {Message} from "../vendor/hyperlane/libs/Message.sol";

/// @title The security module that verifies the hub's messages to one portal.
/// @notice A multisig of the hub's bridge validators, built on Hyperlane's
/// `AbstractMessageIdMultisigIsm` (vendor/hyperlane): Hyperlane's code verifies that the
/// threshold of the validators signed the checkpoint of the message (the origin, the hub's
/// merkle tree, its root and index, and the message's id), with the signatures in the order
/// of the validators. This contract only says which validators and threshold sign a
/// message (`validatorsAndThreshold`).
///
/// The set is not fixed. The hub changes it with a message that the set before the
/// change signs; the portal hands that message's set here (`setValidators`). Messages
/// arrive in any order, so this module keeps every set with the first message nonce that
/// it signs: a message is verified against the set that was in force when the hub queued
/// it. The set that the hub changed from still verifies the messages that it signed.
///
/// Only the portal changes the set, and only on a message that this module verified. The
/// first set is given when the module is deployed. Not upgradeable.
contract RailsIsm is AbstractMessageIdMultisigIsm, AbstractMultisigIsm {
    using Message for bytes;

    /// @notice Hyperlane's type of a message-id multisig module.
    uint8 public constant MESSAGE_ID_MULTISIG =
        uint8(IInterchainSecurityModule.Types.MESSAGE_ID_MULTISIG);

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
    error NoSet(uint64 nonce);
    error EpochOutOfOrder(uint32 epoch, uint32 expected);
    error NonceMismatch(uint32 header, uint256 body);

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
        // Hyperlane counts a threshold in a byte.
        if (threshold == 0 || threshold > validators.length || threshold > type(uint8).max) {
            revert InvalidThreshold();
        }
        uint256 count = _sets.length;
        if (count != 0) {
            ValidatorSet storage last = _sets[count - 1];
            if (fromNonce <= last.fromNonce) revert StaleSet(fromNonce);
            // The hub numbers its sets one by one and sends each change to every portal.
            // A change that arrives before the one it follows would skip that one: its
            // message reverts, and the transport delivers it again after the other.
            if (epoch != last.epoch + 1) revert EpochOutOfOrder(epoch, last.epoch + 1);
        }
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

    /// @notice The validators and the threshold that sign `message`: the set that was in
    /// force when the hub queued it, by its nonce. Hyperlane's `verify` asks this.
    function validatorsAndThreshold(bytes calldata message)
        public
        view
        override
        returns (address[] memory, uint8)
    {
        // The set is chosen by the nonce of the envelope, and the portal marks the nonce
        // of the body as processed. They must be one: otherwise a set that the hub retired
        // could sign a message with an old envelope nonce and a new body nonce.
        uint32 nonce = message.nonce();
        bytes calldata body = message.body();
        if (body.length < 64 || uint256(bytes32(body[32:64])) != uint256(nonce)) {
            revert NonceMismatch(nonce, body.length < 64 ? 0 : uint256(bytes32(body[32:64])));
        }
        ValidatorSet memory set = validatorsFor(nonce);
        // `_push` keeps every threshold within a byte.
        // forge-lint: disable-next-line(unsafe-typecast)
        return (set.validators, uint8(set.threshold));
    }
}
