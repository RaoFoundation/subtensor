// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {
    IInterchainSecurityModule
} from "../vendor/hyperlane/interfaces/IInterchainSecurityModule.sol";
import {
    MessageIdMultisigIsmMetadata
} from "../vendor/hyperlane/isms/libs/MessageIdMultisigIsmMetadata.sol";
import {AbstractMultisigIsm} from "../vendor/hyperlane/isms/multisig/AbstractMultisigIsm.sol";
import {CheckpointLib} from "../vendor/hyperlane/libs/CheckpointLib.sol";
import {Message} from "../vendor/hyperlane/libs/Message.sol";

/// @title The security module that verifies the hub's messages to one portal.
/// @notice A multisig of the hub's bridge validators, built on Hyperlane's
/// `AbstractMultisigIsm` (vendor/hyperlane): Hyperlane's code verifies that the threshold
/// of the validators signed the checkpoint of the message (the origin, the hub's merkle
/// tree, its root and index, and the message's id), with the signatures in the order of
/// the validators. This contract says which validators and threshold sign a message
/// (`validatorsAndThreshold`), and builds the checkpoint as Hyperlane's message-id multisig
/// does, with one difference: the hub's merkle tree is fixed (`hook`).
///
/// The hub's tree is named after the hub's genesis block (`Rails.hook_id`). So a checkpoint
/// that the same validator keys sign for another network, a test network or a clone of
/// the hub, names another tree, and this module refuses it.
///
/// The set is not fixed. The hub changes it with a message that the set before the
/// change signs; the portal hands that message's set here (`setValidators`). Messages
/// arrive in any order, so this module keeps every set with the first message nonce that
/// it signs: a message is verified against the set that was in force when the hub queued
/// it. The set that the hub changed from still verifies the messages that it signed.
///
/// Only the portal changes the set, and only on a message that this module verified. The
/// first set is given when the module is deployed. Not upgradeable.
///
/// A set that left keeps signing the messages of its nonces that are not delivered, and a
/// quorum of it could sign any body for them. When its keys may be lost, the portal's
/// owner retires it (`retire`): from then a later set, the heir, signs those nonces, and
/// the hub has its messages signed again by the heir (`Rails.retire_epochs`).
/// The owner of the portal.
interface IOwned {
    function owner() external view returns (address);
}

contract RailsIsm is AbstractMultisigIsm {
    using Message for bytes;
    using MessageIdMultisigIsmMetadata for bytes;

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
    /// @notice The hub's merkle tree, as its checkpoints name it: the `hook_id` of the
    /// hub's network (the `RailsApi.hub_identity` runtime API).
    bytes32 public immutable hook;
    /// @notice The sets, the oldest first.
    ValidatorSet[] private _sets;

    /// @notice The sets of epochs below this are retired: the heir signs their nonces.
    uint32 public retiredBelow;

    /// @notice The epoch of the set that signs the nonces of the retired sets.
    uint32 public heirEpoch;

    event ValidatorsSet(uint64 fromNonce, uint32 epoch, uint32 threshold, address[] validators);
    event SetsRetired(uint32 below, uint32 heir);

    error OnlyPortal();
    error InvalidThreshold();
    error StaleSet(uint64 fromNonce);
    error NoSet(uint64 nonce);
    error EpochOutOfOrder(uint32 epoch, uint32 expected);
    error NonceMismatch(uint32 header, uint256 body);
    error OnlyOwner();
    error InvalidRetirement(uint32 below, uint32 heir);
    error InvalidValidator(address validator);
    /// @notice The checkpoint names another merkle tree than the hub's: it was signed for
    /// another network.
    error WrongHook(bytes32 hook);

    constructor(
        address portal_,
        bytes32 hook_,
        uint32 epoch,
        uint32 threshold,
        address[] memory validators
    ) {
        portal = portal_;
        hook = hook_;
        _push(0, epoch, threshold, validators);
    }

    /// @dev The checkpoint of Hyperlane's message-id multisig, of the hub's tree only.
    function digest(bytes calldata metadata, bytes calldata message)
        internal
        view
        override
        returns (bytes32)
    {
        bytes32 named = metadata.originMerkleTreeHook();
        if (named != hook) revert WrongHook(named);
        return CheckpointLib.digest(
            message.origin(), named, metadata.root(), metadata.index(), message.id()
        );
    }

    function signatureAt(bytes calldata metadata, uint256 index)
        internal
        pure
        override
        returns (bytes calldata)
    {
        return metadata.signatureAt(index);
    }

    function signatureCount(bytes calldata metadata) public pure override returns (uint256) {
        return metadata.signatureCount();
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
        // A validator listed twice would count twice. The hub sends no such set.
        for (uint256 i = 0; i < validators.length; ++i) {
            if (validators[i] == address(0)) revert InvalidValidator(address(0));
            for (uint256 j = 0; j < i; ++j) {
                if (validators[j] == validators[i]) revert InvalidValidator(validators[i]);
            }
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

    /// @notice Retires the sets of epochs below `below`: the set of epoch `heir` signs
    /// their nonces from now. Only the portal's owner, when keys of a set that left may be
    /// lost. The heir is a set that this module has and that is not retired; retiring
    /// only goes forward. The hub must name the same epochs (`Rails.retire_epochs`), or
    /// the messages of the retired sets wait for signatures that this module refuses.
    function retire(uint32 below, uint32 heir) external {
        if (msg.sender != IOwned(portal).owner()) revert OnlyOwner();
        uint32 first = _sets[0].epoch;
        uint32 last = _sets[_sets.length - 1].epoch;
        if (below <= retiredBelow || below <= first || heir < below || heir > last) {
            revert InvalidRetirement(below, heir);
        }
        retiredBelow = below;
        heirEpoch = heir;
        emit SetsRetired(below, heir);
    }

    /// @notice The set that signs the message of nonce `nonce` to the portal: the set in
    /// force when the hub queued it, or the heir if that set is retired.
    function validatorsFor(uint64 nonce) public view returns (ValidatorSet memory) {
        for (uint256 index = _sets.length; index > 0; index--) {
            ValidatorSet storage set = _sets[index - 1];
            if (set.fromNonce <= nonce) {
                // Sets are numbered one by one from the first, so an epoch is an index.
                if (set.epoch < retiredBelow) return _sets[heirEpoch - _sets[0].epoch];
                return set;
            }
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
