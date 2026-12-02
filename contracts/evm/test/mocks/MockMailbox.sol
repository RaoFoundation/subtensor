// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IMailbox} from "../../src/interfaces/IMailbox.sol";
import {IMessageRecipient} from "../../src/interfaces/IMessageRecipient.sol";

/// @notice A transport for tests: it keeps what was dispatched and delivers what a test
/// tells it to.
contract MockMailbox is IMailbox {
    struct Message {
        uint32 destination;
        bytes32 recipient;
        bytes body;
        uint256 paid;
        address hook;
    }

    uint32 public immutable localDomain;
    /// @notice What `dispatch` charges for a message to any destination.
    uint256 public fee;
    /// @notice What `dispatch` charges on top of `fee` for a message to a destination.
    mapping(uint32 destination => uint256) public extraFee;
    /// @notice What `dispatch` charges on top of that for each byte of a message.
    uint256 public feePerByte;
    /// @notice Destinations that `dispatch` refuses.
    mapping(uint32 destination => bool) public blocked;
    /// @notice Messages that `dispatch` refuses, by the hash of their body.
    mapping(bytes32 body => bool) public refused;
    Message[] public sent;

    constructor(uint32 localDomain_) {
        localDomain = localDomain_;
    }

    function setFee(uint256 fee_) external {
        fee = fee_;
    }

    function setExtraFee(uint32 destination, uint256 extraFee_) external {
        extraFee[destination] = extraFee_;
    }

    function setFeePerByte(uint256 feePerByte_) external {
        feePerByte = feePerByte_;
    }

    function setBlocked(uint32 destination, bool blocked_) external {
        blocked[destination] = blocked_;
    }

    function setRefused(bytes calldata body, bool refused_) external {
        refused[keccak256(body)] = refused_;
    }

    function sentCount() external view returns (uint256) {
        return sent.length;
    }

    function lastBody() external view returns (bytes memory) {
        return sent[sent.length - 1].body;
    }

    function dispatch(
        uint32 destination,
        bytes32 recipient,
        bytes calldata body,
        bytes calldata,
        address hook
    ) external payable returns (bytes32) {
        require(msg.value == _charge(destination, body), "MockMailbox: wrong fee");
        require(!blocked[destination], "MockMailbox: destination blocked");
        require(!refused[keccak256(body)], "MockMailbox: message refused");
        sent.push(Message(destination, recipient, body, msg.value, hook));
        return keccak256(abi.encode(sent.length, destination, recipient, body));
    }

    function quoteDispatch(
        uint32 destination,
        bytes32,
        bytes calldata body,
        bytes calldata,
        address
    ) external view returns (uint256) {
        return _charge(destination, body);
    }

    function _charge(uint32 destination, bytes calldata body) private view returns (uint256) {
        return fee + extraFee[destination] + feePerByte * body.length;
    }

    /// @notice Delivers `body` to `recipient` as a message from `sender` on `origin`.
    function deliver(
        IMessageRecipient recipient,
        uint32 origin,
        bytes32 sender,
        bytes calldata body
    ) external {
        recipient.handle(origin, sender, body);
    }
}
