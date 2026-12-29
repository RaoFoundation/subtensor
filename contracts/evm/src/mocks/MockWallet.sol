// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {IERC1271} from "@openzeppelin/contracts/interfaces/IERC1271.sol";
import {Address} from "@openzeppelin/contracts/utils/Address.sol";
import {Create2} from "@openzeppelin/contracts/utils/Create2.sol";
import {ECDSA} from "@openzeppelin/contracts/utils/cryptography/ECDSA.sol";

/// @notice A contract wallet for local networks and tests: one owner key and nothing
/// else. It does what its owner tells it to, and it takes a signature as its own if its
/// owner made it (ERC-1271). It shows that a payer of the rails need not have a key.
/// Never deploy it where it could hold money.
contract MockWallet is IERC1271 {
    address public immutable owner;

    error OnlyOwner();

    constructor(address owner_) {
        owner = owner_;
    }

    /// @notice Calls `target` with `data`, as this wallet. Only the owner.
    function execute(address target, bytes calldata data) external returns (bytes memory) {
        if (msg.sender != owner) revert OnlyOwner();
        return Address.functionCall(target, data);
    }

    /// @inheritdoc IERC1271
    function isValidSignature(bytes32 hash, bytes calldata signature)
        external
        view
        returns (bytes4)
    {
        (address signer, ECDSA.RecoverError error,) = ECDSA.tryRecover(hash, signature);
        bool isOwners = error == ECDSA.RecoverError.NoError && signer == owner;
        return isOwners ? IERC1271.isValidSignature.selector : bytes4(0xffffffff);
    }
}

/// @notice Deploys a `MockWallet` for an owner at an address that is known before the
/// wallet exists. For local networks and tests of a wallet that is not deployed yet.
contract MockWalletFactory {
    /// @notice Deploys the wallet of `owner`. Reverts if it exists.
    function deploy(address owner) external returns (MockWallet) {
        return new MockWallet{salt: bytes32(0)}(owner);
    }

    /// @notice Where the wallet of `owner` is, or will be.
    function walletOf(address owner) external view returns (address) {
        bytes memory creation = bytes.concat(type(MockWallet).creationCode, abi.encode(owner));
        return Create2.computeAddress(bytes32(0), keccak256(creation));
    }
}
