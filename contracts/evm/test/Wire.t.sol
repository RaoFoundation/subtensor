// SPDX-License-Identifier: MIT
pragma solidity ^0.8.24;

import {Test} from "forge-std/Test.sol";

import {Wire} from "../src/Wire.sol";

/// @notice Exposes the library's calldata functions to the tests.
contract WireHarness {
    function check(Wire.Destination calldata destination) external pure {
        Wire.check(destination);
    }

    function kind(bytes calldata body) external pure returns (uint8) {
        return Wire.kind(body);
    }

    function decodeOrder(bytes calldata body) external pure returns (Wire.Order memory) {
        return Wire.decodeOrder(body);
    }

    function decodeCredit(bytes calldata body) external pure returns (Wire.Credit memory) {
        return Wire.decodeCredit(body);
    }

    function decodeRegisterToken(bytes calldata body)
        external
        pure
        returns (Wire.RegisterToken memory)
    {
        return Wire.decodeRegisterToken(body);
    }

    function decodeOrderLimit(bytes calldata body) external pure returns (uint64, uint64) {
        return Wire.decodeOrderLimit(body);
    }

    function decodeLimits(bytes calldata body) external pure returns (Wire.LimitsUpdate memory) {
        return Wire.decodeLimits(body);
    }

    function decodeRenameToken(bytes calldata body)
        external
        pure
        returns (uint64, uint16, string memory)
    {
        return Wire.decodeRenameToken(body);
    }

    function decodeNetuidLimit(bytes calldata body)
        external
        pure
        returns (Wire.NetuidLimitUpdate memory)
    {
        return Wire.decodeNetuidLimit(body);
    }
}

/// @notice The vectors of `golden_vectors` in `pallets/rails/src/wire.rs`: the hub
/// writes and reads exactly these bytes.
contract WireTest is Test {
    WireHarness internal wire = new WireHarness();

    bytes internal constant ORDER = hex"0000000000000000000000000000000000000000000000000000000000000001"
        hex"0000000000000000000000000000000000000000000000000000000000000007"
        hex"000000000000000000000000aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        hex"0000000000000000000000000000000000000000000000000000000000000000"
        hex"0000000000000000000000000000000000000000000000000000000000000000"
        hex"0000000000000000000000000000000000000000000000000000003a35294400"
        hex"0000000000000000000000000000000000000000000000000000000000000002"
        hex"0000000000000000000000000000000000000000000000000000000000000040"
        hex"000000000000000000000000bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        hex"0000000000000000000000000000000000000000000000000000000000000000"
        hex"00000000000000000000000000000000000000000000000000000000000003e8"
        hex"00000000000000000000000000000000000000000000000000000000713fb300";

    bytes internal constant CREDIT = hex"0000000000000000000000000000000000000000000000000000000000000001"
        hex"0000000000000000000000000000000000000000000000000000000000000009"
        hex"0000000000000000000000000000000000000000000000000000000000000002"
        hex"0000000000000000000000000000000000000000000000000000000000000040"
        hex"000000000000000000000000bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        hex"00000000000000000000000000000000000000000000000000000000075bcd15"
        hex"0000000000000000000000000000000000000000000000000000000000000001"
        hex"0000000000000000000000000000000000000000000000000000000000000007"
        hex"0000000000000000000000000000000000000000000000000000000000000000"
        hex"0000000000000000000000000000000000000000000000000f43fc2c04ee0000"
        hex"0000000000000000000000000000000000000000000000000000000000000002";

    bytes internal constant ORDER_LIMIT = hex"0000000000000000000000000000000000000000000000000000000000000003"
        hex"000000000000000000000000000000000000000000000000000000000000000b"
        hex"0000000000000000000000000000000000000000000000000000000000000040";

    bytes internal constant RENAME_TOKEN = hex"000000000000000000000000000000000000000000000000000000000000000a"
        hex"000000000000000000000000000000000000000000000000000000000000000b"
        hex"0000000000000000000000000000000000000000000000000000000000000040"
        hex"0000000000000000000000000000000000000000000000000000000000000080"
        hex"0000000000000000000000000000000000000000000000000000000000000006"
        hex"4368757465730000000000000000000000000000000000000000000000000000";
    bytes internal constant REGISTER_TOKEN = hex"0000000000000000000000000000000000000000000000000000000000000002"
        hex"0000000000000000000000000000000000000000000000000000000000000003"
        hex"0000000000000000000000000000000000000000000000000000000000000040"
        hex"0000000000000000000000006464646464646464646464646464646464646464"
        hex"00000000000000000000000000000000000000000000000000000000000000c0"
        hex"0000000000000000000000000000000000000000000000000000000000000100"
        hex"0000000000000000000000000000000000000000000000000000000000000006"
        hex"4368757465730000000000000000000000000000000000000000000000000000"
        hex"0000000000000000000000000000000000000000000000000000000000000006"
        hex"4348555445530000000000000000000000000000000000000000000000000000";

    /// The limits that every chain starts with on the hub, as version 2.
    bytes internal constant LIMITS = hex"0000000000000000000000000000000000000000000000000000000000000004"
        hex"000000000000000000000000000000000000000000000000000000000000000d"
        hex"0000000000000000000000000000000000000000000000000000000000000002"
        hex"00000000000000000000000000000000000000000000000000002d79883d2000"
        hex"000000000000000000000000000000000000000000000000000001d1a94a2000"
        hex"0000000000000000000000000000000000000000000000000000048c27395000"
        hex"000000000000000000000000000000000000000000000000000001d1a94a2000"
        hex"000000000000000000000000000000000000000000000000000000012a05f200"
        hex"000000000000000000000000000000000000000000000000000001d1a94a2000";

    /// The registration of the token of basket 7.
    bytes internal constant REGISTER_BASKET = hex"0000000000000000000000000000000000000000000000000000000000000007"
        hex"000000000000000000000000000000000000000000000000000000000000000f"
        hex"0000000000000000000000000000000000000000000000000000000000000007"
        hex"000000000000000000000000bebebebebebebebebebebebebebebebebebebebe"
        hex"00000000000000000000000000000000000000000000000000000000000000c0"
        hex"0000000000000000000000000000000000000000000000000000000000000100"
        hex"000000000000000000000000000000000000000000000000000000000000001a"
        hex"42697474656e736f722056616c696461746f72204261736b6574000000000000"
        hex"0000000000000000000000000000000000000000000000000000000000000004"
        hex"4245544100000000000000000000000000000000000000000000000000000000";

    bytes internal constant NETUID_LIMIT = hex"0000000000000000000000000000000000000000000000000000000000000005"
        hex"000000000000000000000000000000000000000000000000000000000000000e"
        hex"0000000000000000000000000000000000000000000000000000000000000003"
        hex"0000000000000000000000000000000000000000000000000000000000000040"
        hex"0000000000000000000000000000000000000000000000000000000000000001"
        hex"000000000000000000000000000000000000000000000000000000746a528800";

    function test_AnOrderEncodesToTheBytesTheHubReads() public pure {
        Wire.Order memory order = Wire.Order({
            version: Wire.ORDER_VERSION,
            nonce: 7,
            payer: 0xaAaAaAaaAaAaAaaAaAAAAAAAAaaaAaAaAaaAaaAa,
            source: Wire.ASSET_STABLE,
            sourceNetuid: 0,
            amount: 250_000_000_000,
            destination: Wire.TO_ALPHA,
            destinationNetuid: 64,
            recipient: bytes32(uint256(uint160(0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB))),
            beneficiary: address(0),
            minOut: 1_000,
            deadline: 1_900_000_000
        });
        assertEq(Wire.encode(order), ORDER);
        assertEq(Wire.encode(order).length, 384);
    }

    function test_AnOrderDecodesFromTheBytesTheHubReads() public view {
        Wire.Order memory order = wire.decodeOrder(ORDER);
        assertEq(order.nonce, 7);
        assertEq(order.payer, 0xaAaAaAaaAaAaAaaAaAAAAAAAAaaaAaAaAaaAaaAa);
        assertEq(order.amount, 250_000_000_000);
        assertEq(order.destination, Wire.TO_ALPHA);
        assertEq(order.destinationNetuid, 64);
        assertEq(order.deadline, 1_900_000_000);
    }

    function test_ACreditDecodesFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(CREDIT), Wire.KIND_CREDIT);
        Wire.Credit memory credit = wire.decodeCredit(CREDIT);
        assertEq(credit.nonce, 9);
        assertEq(credit.asset, Wire.ASSET_ALPHA);
        assertEq(credit.netuid, 64);
        assertEq(credit.to, 0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB);
        assertEq(credit.amount, 123_456_789);
        assertTrue(credit.answersOrder);
        assertEq(credit.order, 7);
        assertFalse(credit.refund);
        assertEq(credit.rate, 1.1e18);
        assertEq(credit.orderLimit, 2);
    }

    function test_AnOrderLimitDecodesFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(ORDER_LIMIT), Wire.KIND_ORDER_LIMIT);
        (uint64 nonce, uint64 orderLimit) = wire.decodeOrderLimit(ORDER_LIMIT);
        assertEq(nonce, 11);
        assertEq(orderLimit, 64);
    }

    function test_TheLimitsDecodeFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(LIMITS), Wire.KIND_LIMITS);
        Wire.LimitsUpdate memory update = wire.decodeLimits(LIMITS);
        assertEq(update.nonce, 13);
        assertEq(update.version, 2);
        assertEq(update.limits.escrowCap, 50_000e9);
        assertEq(update.limits.perMessage, 2_000e9);
        assertEq(update.limits.chainHourly, 5_000e9);
        assertEq(update.limits.netuidHourly, 2_000e9);
        assertEq(update.limits.minDeposit, 5e9);
        assertEq(update.limits.basketHourly, 2_000e9);
        assertEq(LIMITS.length, 288);
    }

    function test_TheRateOfASubnetDecodesFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(NETUID_LIMIT), Wire.KIND_NETUID_LIMIT);
        Wire.NetuidLimitUpdate memory update = wire.decodeNetuidLimit(NETUID_LIMIT);
        assertEq(update.nonce, 14);
        assertEq(update.version, 3);
        assertEq(update.netuid, 64);
        assertTrue(update.own);
        assertEq(update.hourly, 500e9);
    }

    function test_TheRegistrationOfABasketDecodesFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(REGISTER_BASKET), Wire.KIND_REGISTER_BASKET);
        // Laid out as the registration of an alpha token: the basket's id is where the
        // netuid is.
        Wire.RegisterToken memory register = wire.decodeRegisterToken(REGISTER_BASKET);
        assertEq(register.nonce, 15);
        assertEq(register.netuid, 7);
        assertEq(register.token, 0xBEbeBeBEbeBebeBeBEBEbebEBeBeBebeBeBebebe);
        assertEq(register.name, "Bittensor Validator Basket");
        assertEq(register.symbol, "BETA");
    }

    function test_ABasketIsADestinationWithAnAddressAndAnId() public view {
        address to = 0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB;
        wire.check(Wire.Destination(Wire.TO_BASKET, 7, bytes32(uint256(uint160(to))), address(0)));
        wire.check(Wire.Destination(Wire.TO_BASKET, 0, bytes32(uint256(uint160(to))), address(0)));
    }

    function test_ABasketForNoAddressOrWithABeneficiaryIsRefused() public {
        vm.expectRevert(Wire.NoRecipient.selector);
        wire.check(Wire.Destination(Wire.TO_BASKET, 7, bytes32(0), address(0)));
        bytes32 notAnAddress = keccak256("an account on Bittensor");
        vm.expectRevert(abi.encodeWithSelector(Wire.NotAnAddress.selector, notAnAddress));
        wire.check(Wire.Destination(Wire.TO_BASKET, 7, notAnAddress, address(0)));
        vm.expectRevert(Wire.UnusedField.selector);
        wire.check(Wire.Destination(Wire.TO_BASKET, 7, bytes32(uint256(1)), address(0xBB)));
        vm.expectRevert(abi.encodeWithSelector(Wire.UnknownDestination.selector, 7));
        wire.check(Wire.Destination(7, 0, bytes32(uint256(1)), address(0)));
    }

    function test_LimitsThatAreNotWholeDoNotDecode() public {
        // One word short.
        bytes memory short = new bytes(LIMITS.length - 32);
        for (uint256 i = 0; i < short.length; ++i) {
            short[i] = LIMITS[i];
        }
        vm.expectRevert();
        wire.decodeLimits(short);
        // A flag that is neither true nor false.
        bytes memory flag = NETUID_LIMIT;
        flag[32 * 5 - 1] = 0x02;
        vm.expectRevert();
        wire.decodeNetuidLimit(flag);
    }

    function test_ARenameDecodesFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(RENAME_TOKEN), Wire.KIND_RENAME_TOKEN);
        (uint64 nonce, uint16 netuid, string memory name) = wire.decodeRenameToken(RENAME_TOKEN);
        assertEq(nonce, 11);
        assertEq(netuid, 64);
        assertEq(name, "Chutes");
    }

    function test_ATokenRegistrationDecodesFromTheBytesTheHubWrites() public view {
        assertEq(wire.kind(REGISTER_TOKEN), Wire.KIND_REGISTER_TOKEN);
        Wire.RegisterToken memory register = wire.decodeRegisterToken(REGISTER_TOKEN);
        assertEq(register.nonce, 3);
        assertEq(register.netuid, 64);
        assertEq(register.token, 0x6464646464646464646464646464646464646464);
        assertEq(register.name, "Chutes");
        assertEq(register.symbol, "CHUTES");
    }

    function test_AValueAboveItsTypeDoesNotDecode() public {
        // A nonce of 2^64.
        bytes memory dirty = CREDIT;
        dirty[32 + 23] = 0x01;
        vm.expectRevert();
        wire.decodeCredit(dirty);
        // A kind of 256.
        dirty = CREDIT;
        dirty[30] = 0x01;
        vm.expectRevert();
        wire.kind(dirty);
    }

    function test_DestinationsTheHubCannotDecodeAreRefused() public {
        bytes32 someone = bytes32(uint256(uint160(address(0xB0B))));
        wire.check(Wire.Destination(Wire.TO_STABLE, 0, someone, address(0)));
        wire.check(Wire.Destination(Wire.TO_ALPHA, 64, someone, address(0)));
        wire.check(Wire.Destination(Wire.TO_CREDITS, 51, keccak256("service"), address(0xB0B)));
        wire.check(Wire.Destination(Wire.TO_NATIVE_TAO, 0, keccak256("account"), address(0)));

        // An address with bytes above its twenty.
        bytes32 wide = bytes32(uint256(1) << 160);
        vm.expectRevert(abi.encodeWithSelector(Wire.NotAnAddress.selector, wide));
        wire.check(Wire.Destination(Wire.TO_TAO, 0, wide, address(0)));
        // A kind that does not exist.
        vm.expectRevert(abi.encodeWithSelector(Wire.UnknownDestination.selector, 7));
        wire.check(Wire.Destination(7, 0, someone, address(0)));
        // A netuid or a beneficiary where the destination has none.
        vm.expectRevert(Wire.UnusedField.selector);
        wire.check(Wire.Destination(Wire.TO_TAO, 64, someone, address(0)));
        vm.expectRevert(Wire.UnusedField.selector);
        wire.check(Wire.Destination(Wire.TO_NATIVE_TUSD, 0, someone, address(0xB0B)));
    }

    /// The hub would settle such an order, and the spoke could never pay it out.
    function test_NothingIsOrderedForTheZeroAddress() public {
        for (uint8 kind = Wire.TO_STABLE; kind <= Wire.TO_BASKET; ++kind) {
            uint16 netuid =
                kind == Wire.TO_ALPHA || kind == Wire.TO_CREDITS || kind == Wire.TO_BASKET ? 64 : 0;
            address beneficiary = kind == Wire.TO_CREDITS ? address(0xB0B) : address(0);
            vm.expectRevert(Wire.NoRecipient.selector);
            wire.check(Wire.Destination(kind, netuid, bytes32(0), beneficiary));
        }
        // Credits for nobody.
        vm.expectRevert(Wire.NoRecipient.selector);
        wire.check(Wire.Destination(Wire.TO_CREDITS, 51, keccak256("service"), address(0)));
    }

    function testFuzz_AnOrderRoundTrips(Wire.Order memory order) public view {
        Wire.Order memory decoded = wire.decodeOrder(Wire.encode(order));
        assertEq(abi.encode(decoded), abi.encode(order));
    }
}
