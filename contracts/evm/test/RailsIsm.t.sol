// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {MessageHashUtils} from "@openzeppelin/contracts/utils/cryptography/MessageHashUtils.sol";
import {Test} from "forge-std/Test.sol";

import {IOwned, RailsIsm} from "../src/RailsIsm.sol";

contract RailsIsmTest is Test {
    uint32 internal constant HUB_DOMAIN = 964;
    bytes32 internal constant HOOK = bytes32(uint256(0x400C));
    address internal portal = makeAddr("portal");
    uint256[3] internal keys = [uint256(0xA11CE), uint256(0xB0B), uint256(0xCA11)];
    address[] internal validators;
    RailsIsm internal ism;

    function setUp() public {
        // In the order of their addresses, as the hub keeps them.
        for (uint256 i = 0; i < 3; ++i) {
            validators.push(vm.addr(keys[i]));
        }
        ism = new RailsIsm(portal, HOOK, 1, 2, validators);
    }

    function message(uint32 nonce) internal view returns (bytes memory) {
        return abi.encodePacked(
            uint8(3),
            nonce,
            HUB_DOMAIN,
            bytes32(uint256(0x6A7E)),
            uint32(84_532),
            bytes32(uint256(uint160(portal))),
            abi.encode(uint8(1), uint64(nonce))
        );
    }

    /// A message whose envelope nonce is not the nonce of its body.
    function mismatched(uint32 nonce, uint64 bodyNonce) internal view returns (bytes memory) {
        return abi.encodePacked(
            uint8(3),
            nonce,
            HUB_DOMAIN,
            bytes32(uint256(0x6A7E)),
            uint32(84_532),
            bytes32(uint256(uint160(portal))),
            abi.encode(uint8(1), bodyNonce)
        );
    }

    function signed(bytes memory body, uint256[] memory signers)
        internal
        view
        returns (bytes memory metadata)
    {
        return signedFor(HOOK, body, signers);
    }

    /// Signed as the validators would sign it for the hub whose tree is `hook`.
    function signedFor(bytes32 hook, bytes memory body, uint256[] memory signers)
        internal
        view
        returns (bytes memory metadata)
    {
        bytes32 root = keccak256("root");
        uint32 index = 7;
        bytes32 digest = MessageHashUtils.toEthSignedMessageHash(
            keccak256(
                abi.encodePacked(
                    keccak256(abi.encodePacked(HUB_DOMAIN, hook, "HYPERLANE")),
                    root,
                    index,
                    keccak256(body)
                )
            )
        );
        metadata = abi.encodePacked(hook, root, index);
        for (uint256 i = 0; i < signers.length; ++i) {
            (uint8 v, bytes32 r, bytes32 s) = vm.sign(signers[i], digest);
            metadata = abi.encodePacked(metadata, r, s, v);
        }
    }

    function pick(uint256 a, uint256 b) internal view returns (uint256[] memory list) {
        list = new uint256[](2);
        list[0] = keys[a];
        list[1] = keys[b];
    }

    function test_TheThresholdOfTheSetSignsAMessage() public view {
        bytes memory body = message(0);
        assertTrue(ism.verify(signed(body, pick(0, 2)), body));
        assertTrue(ism.verify(signed(body, pick(1, 2)), body));
    }

    function test_ACheckpointOfAnotherNetworkIsRefused() public {
        // The same keys sign for a test network, whose hub names another tree.
        bytes32 testnet = bytes32(uint256(0x7E57));
        bytes memory body = message(0);
        bytes memory metadata = signedFor(testnet, body, pick(0, 2));
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.WrongHook.selector, testnet));
        ism.verify(metadata, body);
    }

    function test_ASetWithAValidatorTwiceOrNoneIsRefused() public {
        address[] memory twice = new address[](2);
        twice[0] = validators[0];
        twice[1] = validators[0];
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.InvalidValidator.selector, validators[0]));
        new RailsIsm(portal, HOOK, 1, 2, twice);
        address[] memory none = new address[](1);
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.InvalidValidator.selector, address(0)));
        new RailsIsm(portal, HOOK, 1, 1, none);
    }

    function test_TooFewOrOutOfOrderSignaturesFail() public {
        bytes memory body = message(0);
        uint256[] memory one = new uint256[](1);
        one[0] = keys[0];
        bytes memory metadata = signed(body, one);
        // Too few signatures: Hyperlane reads past the metadata.
        vm.expectRevert();
        ism.verify(metadata, body);
        metadata = signed(body, pick(2, 0));
        vm.expectRevert(bytes("!threshold"));
        ism.verify(metadata, body);
        // The same validator twice.
        metadata = signed(body, pick(1, 1));
        vm.expectRevert(bytes("!threshold"));
        ism.verify(metadata, body);
    }

    function test_AStrangerSignsNothing() public {
        bytes memory body = message(0);
        uint256[] memory list = pick(0, 1);
        list[1] = 0xBAD;
        bytes memory metadata = signed(body, list);
        vm.expectRevert(bytes("!threshold"));
        ism.verify(metadata, body);
    }

    function test_TheNewSetSignsTheMessagesAfterTheChange() public {
        address[] memory next = new address[](1);
        next[0] = validators[2];
        vm.prank(portal);
        ism.setValidators(5, 2, 1, next);
        uint256[] memory last = new uint256[](1);
        last[0] = keys[2];
        // Message 4 is the old set's.
        bytes memory body = message(4);
        bytes memory metadata = signed(body, last);
        // Too few signatures: Hyperlane reads past the metadata.
        vm.expectRevert();
        ism.verify(metadata, body);
        body = message(5);
        assertTrue(ism.verify(signed(body, last), body));
        // A set for messages before the newest is refused.
        vm.prank(portal);
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.StaleSet.selector, uint64(5)));
        ism.setValidators(5, 3, 1, next);
    }

    /// A retired set cannot sign a message for a new body nonce under an old envelope
    /// nonce: the module refuses a message whose two nonces differ.
    function test_TheEnvelopeNonceIsTheBodyNonce() public {
        bytes memory body = mismatched(0, 9);
        bytes memory metadata = signed(body, pick(0, 2));
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.NonceMismatch.selector, uint32(0), 9));
        ism.verify(metadata, body);
    }

    /// A change of the validators that arrives before the change it follows is refused,
    /// and taken after it.
    function test_ChangesOfTheSetApplyInOrder() public {
        address[] memory next = new address[](1);
        next[0] = validators[2];
        vm.prank(portal);
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.EpochOutOfOrder.selector, 3, 2));
        ism.setValidators(9, 3, 1, next);
        vm.prank(portal);
        ism.setValidators(5, 2, 1, next);
        vm.prank(portal);
        ism.setValidators(9, 3, 1, next);
    }

    /// The portal's owner retires a set that left: its keys sign nothing more, and the
    /// heir signs the nonces that it had.
    function test_TheOwnerRetiresASetAndTheHeirSignsItsNonces() public {
        address owner = makeAddr("owner");
        vm.mockCall(portal, abi.encodeWithSelector(IOwned.owner.selector), abi.encode(owner));
        address[] memory next = new address[](1);
        next[0] = validators[2];
        vm.prank(portal);
        ism.setValidators(5, 2, 1, next);
        // The old set signs its message 4 while it is not retired.
        bytes memory body = message(4);
        assertTrue(ism.verify(signed(body, pick(0, 1)), body));
        // Only the owner retires, and only toward a set that the module has.
        vm.expectRevert(RailsIsm.OnlyOwner.selector);
        ism.retire(2, 2);
        vm.startPrank(owner);
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.InvalidRetirement.selector, 2, 3));
        ism.retire(2, 3);
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.InvalidRetirement.selector, 1, 2));
        ism.retire(1, 2);
        ism.retire(2, 2);
        vm.stopPrank();
        // The old keys no longer sign message 4; the heir does.
        vm.expectRevert();
        ism.verify(signed(body, pick(0, 1)), body);
        uint256[] memory heir = new uint256[](1);
        heir[0] = keys[2];
        assertTrue(ism.verify(signed(body, heir), body));
        // Retiring goes forward only.
        vm.prank(owner);
        vm.expectRevert(abi.encodeWithSelector(RailsIsm.InvalidRetirement.selector, 2, 2));
        ism.retire(2, 2);
    }
}
